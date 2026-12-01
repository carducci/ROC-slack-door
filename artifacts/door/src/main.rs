//! `roc-slack-door`: the door. It reads the host's configuration, holds the Socket Mode
//! connection, serves the Slack resources over a Unix socket in the state directory, and writes
//! the inbox through its own kernel (slack-resources 4.x).

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

mod config;
#[cfg(test)]
mod file_tests;
#[cfg(test)]
mod post_tests;
mod serve;
mod socket;
mod web_api;

use config::Config;
use roc_slack_door::{catch_up, Delivery, Inbox, SlackTransport, Threads};
use socket::Heard;

/// How often the inbox loop takes what Socket Mode has heard.
const POLL: Duration = Duration::from_millis(200);

/// The time now, in Unix seconds.
fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs())
}

/// Takes in what Socket Mode heard, in order, at `now` (Unix seconds), and returns what it
/// delivers: on each `hello`, the catch-up of what was said while the door was away, before
/// anything heard after it; each event as the inbox decides. `link` is told each `hello` and
/// each lost connection.
fn take_in<T: SlackTransport>(
    heard: Vec<Heard>,
    link: &serve::Link,
    inbox: &mut Inbox,
    threads: &mut Threads<T>,
    now: u64,
) -> Vec<(String, Delivery)> {
    let mut deliveries = Vec::new();
    for heard in heard {
        match heard {
            Heard::Connected => {
                link.hello();
                deliveries.extend(catch_up(inbox, threads, now));
            }
            Heard::Lost(at) => link.lost(at),
            Heard::Event(event) => match inbox.deliver_to(event, threads) {
                Ok(delivery) => deliveries.extend(delivery),
                Err(e) => eprintln!("roc-slack-door: the inbox could not record an event: {e}"),
            },
        }
    }
    deliveries
}

fn main() -> ExitCode {
    // The one argument is the host's configuration file: `roc-slack-door --config PATH`.
    let args: Vec<String> = std::env::args().skip(1).collect();
    let file: BTreeMap<String, String> = match args.as_slice() {
        [flag, path] if flag == "--config" => match std::fs::read_to_string(path) {
            Ok(text) => config::parse_file(&text),
            Err(e) => {
                eprintln!("roc-slack-door: cannot read {path}: {e}");
                return ExitCode::from(2);
            }
        },
        [] => BTreeMap::new(),
        _ => {
            eprintln!("usage: roc-slack-door [--config PATH]");
            return ExitCode::from(2);
        }
    };
    match Config::resolve(&file, |name| std::env::var(name).ok()) {
        Ok(config) => run(config),
        Err(refused) => {
            for problem in &refused.0 {
                eprintln!("roc-slack-door: refusing to start: {problem}");
            }
            ExitCode::from(2)
        }
    }
}

/// Starts the door and runs it until the process stops: the Socket Mode connection, the Web API,
/// the kernel on `door.sock` in the state directory, and the inbox loop that writes deliveries
/// through that kernel.
fn run(config: Config) -> ExitCode {
    // Private whatever the umask: ikigai-ipc refuses to serve a socket others can replace.
    let mut state_dir = std::fs::DirBuilder::new();
    std::os::unix::fs::DirBuilderExt::mode(state_dir.recursive(true), 0o700);
    if let Err(e) = state_dir.create(&config.state_dir) {
        eprintln!("roc-slack-door: cannot create the state directory: {e}");
        return ExitCode::from(2);
    }
    // The mode above reaches only a directory made now; one a previous start made keeps its own.
    let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
    if let Err(e) = std::fs::set_permissions(&config.state_dir, private) {
        eprintln!("roc-slack-door: cannot make the state directory private: {e}");
        return ExitCode::from(2);
    }

    let (events_tx, events_rx) = mpsc::channel();
    let app_token = config.app_token.clone();
    thread::spawn(move || socket::run(&app_token, &events_tx));

    let api = web_api::WebApi::new(&config.bot_token, events_rx);
    let named: Vec<(String, String)> = config
        .channels
        .iter()
        .map(|c| (c.name.clone(), c.id.clone()))
        .collect();
    let threads = match Threads::open_channels(&config.state_dir, &named, api) {
        Ok(threads) => Arc::new(Mutex::new(threads)),
        Err(e) => {
            eprintln!("roc-slack-door: cannot open the thread map: {e}");
            return ExitCode::from(2);
        }
    };
    let speaking: Vec<(String, String, Vec<String>)> = config
        .channels
        .iter()
        .map(|c| (c.name.clone(), c.id.clone(), c.speakers.clone()))
        .collect();
    let mut inbox = match Inbox::open_channels(&config.state_dir, "", &speaking) {
        Ok(inbox) => inbox,
        Err(e) => {
            eprintln!("roc-slack-door: cannot open the inbox: {e}");
            return ExitCode::from(2);
        }
    };
    for (name, accepts) in config.file_accepts() {
        inbox.accept_files(&name, accepts);
    }

    let declared = config.channels.iter().map(|c| c.name.clone()).collect();
    let spaces = config.state_dir.join("spaces");
    let intray = serve::intray(spaces.clone());
    // Away from Slack from the start until the first `hello`.
    let link = serve::Link::starting(SystemTime::now(), SystemTime::now);
    let kernel = Arc::new(serve::kernel_with(
        Arc::clone(&threads),
        spaces,
        declared,
        link.clone(),
        config.post_files.clone(),
    ));
    let socket_path = config.state_dir.join("door.sock");
    println!("roc-slack-door: serving {}", socket_path.display());
    let serving = Arc::clone(&kernel);
    let serve_path = socket_path.clone();
    thread::spawn(move || {
        if let Err(e) = ikigai_ipc::serve_shared(serving, &serve_path) {
            eprintln!("roc-slack-door: the socket stopped serving: {e}");
        }
        // A door with no socket has nothing to mount: stop, so the service manager sees it.
        std::process::exit(1);
    });

    loop {
        let deliveries = {
            let mut threads = match threads.lock() {
                Ok(threads) => threads,
                Err(_) => {
                    eprintln!("roc-slack-door: the thread map is poisoned; stopping");
                    return ExitCode::from(1);
                }
            };
            let heard = threads.transport_mut().take_heard();
            take_in(heard, &link, &mut inbox, &mut *threads, unix_now())
        };
        if let Err(e) = inbox.save_watermarks() {
            eprintln!("roc-slack-door: the watermarks could not be saved: {e}");
        }
        for (name, delivery) in &deliveries {
            if let Err(why) = serve::drop_delivery(&intray, name, delivery) {
                eprintln!("roc-slack-door: a delivery was not written to the inbox: {why}");
            }
        }
        thread::sleep(POLL);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use roc_slack_door::{Event, FakeSlack, HistoryMessage};

    /// 2026-11-29T13:16:00Z.
    const BEFORE: u64 = 1_795_958_160;

    fn door(name: &str) -> (Inbox, Threads<FakeSlack>) {
        let dir = std::env::temp_dir().join(format!("roc-door-take-in-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let named = [("gonk-chat".to_owned(), "C1".to_owned())];
        let threads = Threads::open_channels(&dir, &named, FakeSlack::new()).unwrap();
        let speaking = [("gonk-chat".to_owned(), "C1".to_owned(), vec!["U1".to_owned()])];
        (Inbox::open_channels(&dir, "", &speaking).unwrap(), threads)
    }

    fn text(delivery: &(String, Delivery)) -> &str {
        match &delivery.1 {
            Delivery::Message { text, .. } => text,
            Delivery::Reaction { name, .. } => name,
        }
    }

    #[test]
    fn a_lost_connection_and_a_hello_are_told_to_the_link() {
        let (mut inbox, mut threads) = door("link");
        let now = Arc::new(Mutex::new(UNIX_EPOCH + Duration::from_secs(BEFORE)));
        let clock = Arc::clone(&now);
        let link = serve::Link::starting(UNIX_EPOCH, move || *clock.lock().unwrap());
        take_in(vec![Heard::Connected], &link, &mut inbox, &mut threads, BEFORE);
        assert_eq!(link.away_since(), None);
        let dropped = UNIX_EPOCH + Duration::from_secs(BEFORE + 60);
        take_in(vec![Heard::Lost(dropped)], &link, &mut inbox, &mut threads, BEFORE + 60);
        *now.lock().unwrap() = dropped + serve::AWAY_GRACE;
        assert_eq!(link.away_since(), Some(dropped));
        take_in(vec![Heard::Connected], &link, &mut inbox, &mut threads, BEFORE + 180);
        assert_eq!(link.away_since(), None);
    }

    #[test]
    fn a_hello_catches_up_before_an_event_heard_after_it_is_taken_in() {
        let (mut inbox, mut threads) = door("order");
        let link = serve::Link::connected();
        take_in(vec![Heard::Connected], &link, &mut inbox, &mut threads, BEFORE);
        let missed = HistoryMessage {
            ts: format!("{}.000100", BEFORE + 3600),
            user: "U1".to_owned(),
            thread_ts: None,
            latest_reply: None,
            subtype: None,
            text: "said while the door was away".to_owned(),
            files: Vec::new(),
        };
        threads.transport_mut().say("C1", missed);
        let live = Event::Message {
            id: "Ev1".to_owned(),
            channel: "C1".to_owned(),
            user: "U1".to_owned(),
            ts: format!("{}.000100", BEFORE + 7200),
            thread: None,
            text: "heard after the hello".to_owned(),
            files: Vec::new(),
        };
        let heard = vec![
            Heard::Lost(UNIX_EPOCH + Duration::from_secs(BEFORE + 60)),
            Heard::Connected,
            Heard::Event(live),
        ];
        let delivered = take_in(heard, &link, &mut inbox, &mut threads, BEFORE + 7300);
        let texts: Vec<&str> = delivered.iter().map(text).collect();
        assert_eq!(texts, ["said while the door was away", "heard after the hello"]);
    }
}
