//! Runs every scenario vector in `openspec/vectors.json` against the library and its fake.
//!
//! A vector is a list of steps, run in order against a fresh door. A step either acts (`write`,
//! `read`, `react`, `feed`, `accept`, `serve`, `fail_next`, `restart`, `restart_inbox`, `say`,
//! `connect`, `rate_limit_read`) or checks (`inbox`, `posts`, `reactions`, `downloads`, `stored`,
//! `describe`, `watermark`, `history_reads_from`). A time is written `2026-11-29T13:16:00Z`. An `expect` is the outcome a call should have: `"ok"`, a refusal's code such as
//! `"bad-key"`, or `"unavailable"` / `"unavailable:<seconds>"`. In an expected message or
//! delivery only the fields written are compared; `"$root"` stands for the opening message's
//! timestamp the vector has seen. A vector for a scenario the library cannot reach (it reads
//! the door's configuration) is marked `"door": true` and skipped here; the door's own tests
//! cover it.

use std::fs;
use std::path::{Path, PathBuf};

use roc_slack_door::{
    catch_up, descriptions, scope, to_json, utc, Accepts, Delivery, Event, FakeSlack,
    HistoryMessage, Inbox, SlackFile, SlackTransport, ThreadError, Threads, TransportError, POST,
    READ, REACT,
};
use ikigai_core::Capability;
use serde_json::{json, Value};

const CHANNEL: &str = "C1";
/// The name the host gives the channel under test.
const NAME: &str = "gonk-chat";
const BOT: &str = "UBOT";
/// The second channel the host declares, with its own speaker.
const OTHER_NAME: &str = "fixme";
const OTHER_CHANNEL: &str = "C2";
/// How many vectors are for scenarios that read the door's configuration or its kernel, which
/// the door's own tests cover.
const DOOR_ONLY: usize = 40;
/// The bytes a vector's `serve` names: a PNG screenshot, a Windows executable, and an MP4.
const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR a screenshot";
const EXE: &[u8] = b"MZ\x90\0\x03\0\0\0 a Windows executable";
const MP4: &[u8] = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41 a video";

fn channels() -> [(String, String); 2] {
    [
        (NAME.to_owned(), CHANNEL.to_owned()),
        (OTHER_NAME.to_owned(), OTHER_CHANNEL.to_owned()),
    ]
}

fn speakers() -> [(String, String, Vec<String>); 2] {
    [
        (NAME.to_owned(), CHANNEL.to_owned(), vec!["U1".to_owned()]),
        (OTHER_NAME.to_owned(), OTHER_CHANNEL.to_owned(), vec!["U2".to_owned()]),
    ]
}

/// The Slack id of the declared channel `name`, or an undeclared name as it is.
fn id_named(name: &str) -> String {
    channels()
        .into_iter()
        .find(|(declared, _)| declared == name)
        .map_or_else(|| name.to_owned(), |(_, id)| id)
}

/// The door under test: its thread map, its inbox, and what the vector has learned so far.
struct World {
    dir: PathBuf,
    threads: Threads<FakeSlack>,
    inbox: Inbox,
    /// The opening message's timestamp, once the vector has opened a thread.
    root: Option<String>,
    /// How many events the vector has fed, to number them.
    fed: usize,
    /// What the catch-ups of `connect` steps delivered since the last `inbox` step.
    caught: Vec<Value>,
}

impl World {
    fn open(dir: &Path) -> World {
        World {
            dir: dir.to_owned(),
            threads: Threads::open_channels(dir, &channels(), FakeSlack::new()).unwrap(),
            inbox: Inbox::open_channels(dir, BOT, &speakers()).unwrap(),
            root: None,
            fed: 0,
            caught: Vec::new(),
        }
    }

    fn restart(&mut self) {
        self.threads = Threads::open_channels(&self.dir, &channels(), FakeSlack::new()).unwrap();
        self.restart_inbox();
    }

    /// Opens the inbox again from what it saved, as a door that stopped would; Slack keeps what
    /// it holds.
    fn restart_inbox(&mut self) {
        self.inbox = Inbox::open_channels(&self.dir, BOT, &speakers()).unwrap();
    }

    /// Replaces `"$root"` with the opening message's timestamp.
    fn resolve(&self, expected: &Value) -> Value {
        match expected {
            Value::String(s) if s == "$root" => json!(self.root.clone().unwrap_or_default()),
            // `$png` stands for the PNG's content address, `b3:` and its digest.
            Value::String(s) if s.contains("$png") => {
                json!(s.replace("$png", &ikigai_core::ContentId::of(PNG).to_string()))
            }
            Value::Object(map) => Value::Object(
                map.iter().map(|(k, v)| (k.clone(), self.resolve(v))).collect(),
            ),
            Value::Array(items) => Value::Array(items.iter().map(|v| self.resolve(v)).collect()),
            other => other.clone(),
        }
    }
}

/// What a step's `as` holds: that one capability, in the channel under test; with no `as`, every
/// capability in every declared channel.
fn grants(step: &Value) -> Capability {
    match step.get("as").and_then(Value::as_str) {
        Some("read") => Capability::scoped([scope(NAME, READ)]),
        Some("post") => Capability::scoped([scope(NAME, POST)]),
        Some("react") => Capability::scoped([scope(NAME, REACT)]),
        _ => Capability::scoped(channels().iter().flat_map(|(name, _)| {
            [READ, POST, REACT].map(|action| scope(name, action))
        })),
    }
}

/// The outcome of a call, in the words an `expect` uses.
fn outcome<T>(result: Result<T, ThreadError>) -> String {
    match result {
        Ok(_) => "ok".to_owned(),
        Err(ThreadError::Refused(refusal)) => refusal.code().to_owned(),
        Err(ThreadError::Unavailable {
            retry_after_secs: Some(secs),
        }) => format!("unavailable:{secs}"),
        Err(ThreadError::Unavailable {
            retry_after_secs: None,
        }) => "unavailable".to_owned(),
        Err(ThreadError::Transport(error)) => format!("rejected:{error:?}"),
        Err(ThreadError::State(error)) => format!("state:{error}"),
    }
}

/// Whether `actual` has every field `expected` names, with equal values.
fn subset(actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Object(a), Value::Object(e)) => e
            .iter()
            .all(|(key, value)| a.get(key).is_some_and(|found| subset(found, value))),
        _ => actual == expected,
    }
}

fn expect_outcome(what: &str, actual: &str, step: &Value) -> Result<(), String> {
    let expected = step["expect"].as_str().ok_or("expect is a string here")?;
    if actual == expected {
        Ok(())
    } else {
        Err(format!("{what}: expected {expected:?}, got {actual:?}"))
    }
}

/// Compares a list of objects in order: the same length, each element a subset.
fn expect_list(what: &str, actual: &[Value], expected: &Value) -> Result<(), String> {
    let expected = expected.as_array().ok_or("expected a list")?;
    if actual.len() != expected.len() {
        return Err(format!(
            "{what}: expected {} item(s), got {}: {}",
            expected.len(),
            actual.len(),
            Value::Array(actual.to_vec())
        ));
    }
    for (index, (have, want)) in actual.iter().zip(expected).enumerate() {
        if !subset(have, want) {
            return Err(format!("{what}[{index}]: expected {want}, got {have}"));
        }
    }
    Ok(())
}

fn delivery_json(channel: &str, delivery: &Delivery) -> Value {
    let mut json = match delivery {
        Delivery::Message {
            key,
            user,
            time,
            text,
            files,
        } => json!({ "key": key, "user": user, "time": time, "text": text, "files": files }),
        Delivery::Reaction { key, user, name } => json!({ "key": key, "user": user, "reaction": name }),
    };
    json["channel"] = json!(channel);
    json
}

/// A time a vector writes, `2026-11-29T13:16:00Z`, in Unix seconds.
fn secs_of(time: &str) -> u64 {
    let n = |range: std::ops::Range<usize>| -> i64 { time[range].parse().expect("a time is YYYY-MM-DDTHH:MM:SSZ") };
    // Days from the civil date, as Howard Hinnant's `days_from_civil` counts them.
    let (y, m, d) = (n(0..4), n(5..7), n(8..10));
    let (y, m) = if m <= 2 { (y - 1, m + 9) } else { (y, m - 3) };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + (153 * m + 2) / 5 + d - 1;
    let days = era * 146_097 + doe - 719_468;
    (days * 86_400 + n(11..13) * 3600 + n(14..16) * 60 + n(17..19)) as u64
}

/// The Slack timestamp of a message said at a time a vector writes.
fn ts_of(time: &str) -> String {
    format!("{}.000100", secs_of(time))
}

/// How many objects the store holds: the files under `dir`, at any depth.
fn stored_objects(dir: &Path) -> usize {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| if entry.path().is_dir() { stored_objects(&entry.path()) } else { 1 })
        .sum()
}

fn run_step(world: &mut World, step: &Value) -> Result<(), String> {
    let object = step.as_object().ok_or("a step is an object")?;
    let (kind, args) = object
        .iter()
        .find(|(key, _)| key.as_str() != "expect")
        .ok_or("a step names an action")?;
    match kind.as_str() {
        "write" => {
            let key = args["key"].as_str().unwrap();
            let text = args["text"].as_str().unwrap();
            let channel = args.get("channel").and_then(Value::as_str);
            if let Some(at) = args.get("at").and_then(Value::as_str) {
                world.threads.transport_mut().answer_next_post(&ts_of(at));
            }
            let was_open = match channel {
                Some(name) => world.threads.exists_in(&Capability::root(), name, key).unwrap_or(false),
                None => world.threads.exists(&Capability::root(), key).unwrap_or(false),
            };
            let result = match channel {
                Some(name) => world.threads.write_in(&grants(args), name, key, text),
                None => world.threads.write(&grants(args), key, text),
            };
            let ok = result.is_ok();
            let actual = outcome(result);
            if ok && !was_open {
                world.root = world
                    .threads
                    .transport()
                    .posts()
                    .last()
                    .map(|post| post.ts.clone());
            }
            expect_outcome("write", &actual, step)
        }
        "announce" => {
            let channel = args["channel"].as_str().unwrap();
            let text = args["text"].as_str().unwrap();
            let actual = outcome(world.threads.announce(&grants(args), channel, text));
            expect_outcome("announce", &actual, step)
        }
        "legacy_thread" => {
            // A thread the door opened before channels: a line of its map under the channel's id.
            let line = format!(
                "{}\t{}\t{}\n",
                args["key"].as_str().unwrap(),
                id_named(args["channel"].as_str().unwrap()),
                args["ts"].as_str().unwrap()
            );
            fs::write(world.dir.join("threads.tsv"), line).map_err(|e| e.to_string())?;
            world.restart();
            Ok(())
        }
        "read" => {
            let key = args["key"].as_str().unwrap();
            match &step["expect"] {
                Value::String(_) => {
                    let actual = outcome(world.threads.read(&grants(args), key));
                    expect_outcome("read", &actual, step)
                }
                expected => {
                    let entries = world
                        .threads
                        .read(&grants(args), key)
                        .map_err(|e| format!("read: {}", outcome::<()>(Err(e))))?;
                    let messages: Vec<Value> = serde_json::from_str(&to_json(&entries)).unwrap();
                    expect_list("read", &messages, expected)
                }
            }
        }
        "react" => {
            let key = args["key"].as_str().unwrap();
            let name = args["name"].as_str().unwrap();
            let add = args["add"].as_bool().unwrap_or(true);
            let actual = outcome(world.threads.react(&grants(args), key, name, add));
            expect_outcome("react", &actual, step)
        }
        "feed" => {
            world.fed += 1;
            let n = world.fed;
            let id = args["id"]
                .as_str()
                .map_or_else(|| format!("Ev{n}"), str::to_owned);
            let event = if let Some(message) = args.get("message") {
                let thread = match message.get("in").and_then(Value::as_str) {
                    Some(_) => world.root.clone(),
                    None => None,
                };
                Event::Message {
                    id,
                    channel: message
                        .get("channel")
                        .and_then(Value::as_str)
                        .map_or_else(|| CHANNEL.to_owned(), id_named),
                    user: message["user"].as_str().unwrap_or_default().to_owned(),
                    ts: match message.get("at").and_then(Value::as_str) {
                        Some(at) => ts_of(at),
                        None => format!("1700000{:03}.000001", 100 + n),
                    },
                    thread,
                    text: message["text"].as_str().unwrap_or_default().to_owned(),
                    files: message
                        .get("files")
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .map(|file| SlackFile {
                            id: "F0SHOT0001".to_owned(),
                            size: file["size"].as_u64().unwrap_or_default(),
                            url_private: file["url"].as_str().unwrap_or_default().to_owned(),
                        })
                        .collect(),
                }
            } else {
                let reaction = &args["reaction"];
                Event::Reaction {
                    id,
                    channel: CHANNEL.to_owned(),
                    user: reaction["user"].as_str().unwrap_or_default().to_owned(),
                    message: world.root.clone().unwrap_or_default(),
                    name: reaction["name"].as_str().unwrap_or_default().to_owned(),
                }
            };
            world.threads.transport_mut().feed(event);
            Ok(())
        }
        "inbox" => {
            let events = world.threads.transport_mut().take_events();
            let mut deliveries = std::mem::take(&mut world.caught);
            for event in events {
                if let Some((channel, delivery)) = world
                    .inbox
                    .deliver_to(event, &mut world.threads)
                    .map_err(|e| format!("inbox: {e}"))?
                {
                    deliveries.push(delivery_json(&channel, &delivery));
                }
            }
            expect_list("inbox", &deliveries, &world.resolve(args))
        }
        "accept" => {
            let types = args["types"].as_array().unwrap().iter().map(|t| t.as_str().unwrap().to_owned());
            let accepts = Accepts { types: types.collect(), max_bytes: args["max_bytes"].as_u64().unwrap() };
            world.inbox.accept_files(args["channel"].as_str().unwrap(), accepts);
            Ok(())
        }
        "serve" => {
            let bytes = match args["bytes"].as_str().unwrap_or_default() {
                "png" => PNG,
                "exe" => EXE,
                "mp4" => MP4,
                other => return Err(format!("unknown bytes {other:?}")),
            };
            world.threads.transport_mut().serve_file(args["url"].as_str().unwrap(), bytes);
            Ok(())
        }
        "downloads" => {
            let count = world.threads.transport().downloads().len();
            if Some(count as u64) == args.as_u64() {
                Ok(())
            } else {
                Err(format!("downloads: expected {args}, got {count}"))
            }
        }
        "stored" => {
            let count = stored_objects(&world.dir.join("objects"));
            if Some(count as u64) == args.as_u64() {
                Ok(())
            } else {
                Err(format!("stored: expected {args} object(s), got {count}"))
            }
        }
        "posts" => {
            let posts: Vec<Value> = world
                .threads
                .transport()
                .posts()
                .into_iter()
                .map(|post| json!({ "text": post.text, "thread": post.thread, "channel": post.channel }))
                .collect();
            expect_list("posts", &posts, &world.resolve(args))
        }
        "reactions" => {
            let count = world.threads.transport().reactions().len();
            if Some(count as u64) == args.as_u64() {
                Ok(())
            } else {
                Err(format!("reactions: expected {args}, got {count}"))
            }
        }
        "restart" => {
            world.restart();
            Ok(())
        }
        // The door stops before it saves its watermarks, and starts again.
        "restart_inbox" => {
            world.restart_inbox();
            Ok(())
        }
        // USER posts TEXT at TIME while the door is away: in Slack's history, with no event.
        // `in` names the door's thread, `thread_at` the time of the message the thread opens at.
        "say" => {
            let thread = match (args.get("in"), args.get("thread_at").and_then(Value::as_str)) {
                (Some(_), _) => world.root.clone(),
                (None, Some(at)) => Some(ts_of(at)),
                (None, None) => None,
            };
            let message = HistoryMessage {
                ts: ts_of(args["at"].as_str().ok_or("say: at is a time")?),
                user: args["user"].as_str().unwrap_or_default().to_owned(),
                thread_ts: thread,
                latest_reply: None,
                subtype: None,
                text: args["text"].as_str().unwrap_or_default().to_owned(),
                files: Vec::new(),
            };
            let channel = args.get("channel").and_then(Value::as_str).map_or_else(|| CHANNEL.to_owned(), id_named);
            world.threads.transport_mut().say(&channel, message);
            Ok(())
        }
        // The door connects at TIME: the hello, and the catch-up it runs.
        "connect" => {
            let now = secs_of(args.as_str().ok_or("connect: a time")?);
            for (channel, delivery) in catch_up(&mut world.inbox, &mut world.threads, now) {
                world.caught.push(delivery_json(&channel, &delivery));
            }
            Ok(())
        }
        // The read after AFTER more reads answers is rate-limited.
        "rate_limit_read" => {
            let after = args["after"].as_u64().unwrap_or(0) as usize;
            let retry_after = args["retry_after"].as_u64().unwrap_or(1);
            world.threads.transport_mut().rate_limit_read_after(after, retry_after);
            Ok(())
        }
        "watermark" => {
            let channel = id_named(args["channel"].as_str().ok_or("watermark: a channel")?);
            let actual = world.inbox.watermark(&channel).map(utc);
            match (actual.as_deref(), args["is"].as_str()) {
                (Some(actual), Some(expected)) if actual == expected => Ok(()),
                (actual, expected) => Err(format!("watermark of {channel}: expected {expected:?}, got {actual:?}")),
            }
        }
        // No history read reaches back before TIME, and at least one was made.
        "history_reads_from" => {
            let from = secs_of(args.as_str().ok_or("history_reads_from: a time")?);
            let reads = world.threads.transport().history_reads();
            let secs = |ts: &str| ts.split('.').next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
            match reads.iter().find(|oldest| secs(oldest) < from) {
                _ if reads.is_empty() => Err("history_reads_from: no history was read".to_owned()),
                Some(early) => Err(format!("history was read from {early}, before {from}")),
                None => Ok(()),
            }
        }
        "fail_next" => {
            let failure = match args.as_str().unwrap_or_default() {
                text if text.starts_with("rate-limited:") => TransportError::RateLimited {
                    retry_after_secs: text["rate-limited:".len()..].parse().unwrap(),
                },
                "unavailable" => TransportError::Unavailable("outage".to_owned()),
                other => return Err(format!("unknown failure {other:?}")),
            };
            world.threads.transport_mut().fail_next(failure);
            Ok(())
        }
        "describe" => {
            let resource = args.as_str().unwrap_or_default();
            let found = descriptions()
                .into_iter()
                .find(|meta| meta.resource == resource)
                .ok_or_else(|| format!("no description for {resource}"))?;
            let text = format!("{} {}", found.resource, found.description);
            if text.contains("xoxb-") || text.contains("xapp-") {
                Err(format!("{resource}: the description carries a token"))
            } else {
                Ok(())
            }
        }
        other => Err(format!("unknown step {other:?}")),
    }
}

/// Runs one vector. `Ok(true)` ran, `Ok(false)` was skipped (a door-only vector).
fn run_vector(root: &Path, number: usize, vector: &Value) -> Result<bool, String> {
    if vector.get("door").and_then(Value::as_bool).unwrap_or(false) {
        return Ok(false);
    }
    let id = vector["id"].as_str().unwrap();
    let dir = root.join(format!("vector-{number}"));
    let _ = fs::remove_dir_all(&dir);
    let mut world = World::open(&dir);
    for (index, step) in vector["steps"].as_array().unwrap().iter().enumerate() {
        run_step(&mut world, step).map_err(|why| format!("{id} step {index}: {why}"))?;
    }
    Ok(true)
}

#[test]
fn every_scenario_vector_passes_against_the_fake() {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    let vectors: Value = serde_json::from_str(
        &fs::read_to_string(manifest.join("../../openspec/vectors.json")).unwrap(),
    )
    .unwrap();
    let root = std::env::temp_dir().join(format!("roc-slack-door-vectors-{}", std::process::id()));
    let mut ran = 0;
    let mut skipped = Vec::new();
    for (number, vector) in vectors["scenarios"].as_array().unwrap().iter().enumerate() {
        match run_vector(&root, number, vector) {
            Ok(true) => ran += 1,
            Ok(false) => skipped.push(vector["id"].as_str().unwrap().to_owned()),
            Err(why) => panic!("{why}"),
        }
    }
    assert!(ran > 0, "no vector ran");
    assert_eq!(skipped.len(), DOOR_ONLY, "only the door-only vectors are skipped: {skipped:?}");
    let _ = fs::remove_dir_all(&root);
}
