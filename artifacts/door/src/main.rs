//! `roc-slack-door`: the door. It reads the host's configuration, holds the Socket Mode
//! connection, serves the Slack resources over a Unix socket in the state directory, and writes
//! the inbox through its own kernel (slack-resources 4.x).

use std::collections::BTreeMap;
use std::process::ExitCode;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

mod config;
#[cfg(test)]
mod file_tests;
mod serve;
mod socket;
mod web_api;

use config::Config;
use roc_slack_door::{Inbox, SlackTransport, Threads};

/// How often the inbox loop takes what Socket Mode has heard.
const POLL: Duration = Duration::from_millis(200);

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
    let kernel = Arc::new(serve::kernel(Arc::clone(&threads), spaces, declared));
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
            let events = threads.transport_mut().take_events();
            events
                .into_iter()
                .filter_map(|event| match inbox.deliver_to(event, &mut *threads) {
                    Ok(delivery) => delivery,
                    Err(e) => {
                        eprintln!("roc-slack-door: the inbox could not record an event: {e}");
                        None
                    }
                })
                .collect::<Vec<_>>()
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
