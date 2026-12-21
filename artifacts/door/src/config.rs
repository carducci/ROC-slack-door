//! The host's configuration for the door. Values come from a `KEY=VALUE` file the host names,
//! and environment variables of the same names override it. A start with anything missing or
//! wrong is refused, naming each problem. Nothing here is printed: the tokens are redacted in
//! `Debug`.

use std::collections::BTreeMap;
use std::fmt;
use std::path::PathBuf;

// The media types the door can confirm from a file's bytes, the ones its sniffer knows.
use roc_slack_door::{Accepts, DEFAULT_POST_MAX_BYTES, POSTABLE, SNIFFABLE};

pub const BOT_TOKEN: &str = "SLACK_BOT_TOKEN";
pub const APP_TOKEN: &str = "SLACK_APP_TOKEN";
pub const CHANNELS: &str = "SLACK_CHANNELS";
pub const STATE_DIR: &str = "ROC_STATE_DIR";
pub const POST_FILE_TYPES: &str = "SLACK_POST_FILE_TYPES";
pub const POST_FILE_MAX_BYTES: &str = "SLACK_POST_FILE_MAX_BYTES";

/// Settings that no longer exist, each with what replaces it. Setting one is refused.
const RETIRED: [(&str, &str); 3] = [
    ("SLACK_CHANNEL", "SLACK_CHANNELS and SLACK_CHANNEL_<NAME>_ID"),
    ("SLACK_ALLOWED_USERS", "SLACK_CHANNEL_<NAME>_SPEAKERS"),
    ("ROC_INBOX_SPACE", "the channel's own inbox, urn:slack:channel:<name>:inbox"),
];

/// One channel the host declares: its name, Slack id, and the Slack user ids allowed to speak.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChannelConfig {
    pub name: String,
    pub id: String,
    pub speakers: Vec<String>,
    /// Media types the channel accepts as files; empty means it accepts none.
    pub file_types: Vec<String>,
    /// The most bytes one file may have; `Some` whenever `file_types` is not empty.
    pub file_max_bytes: Option<u64>,
}

/// Everything the door needs from its host.
#[derive(Clone)]
pub struct Config {
    pub bot_token: String,
    pub app_token: String,
    pub channels: Vec<ChannelConfig>,
    pub state_dir: PathBuf,
    /// The files the door posts into threads, in every channel: independent of what a channel
    /// accepts from people.
    pub post_files: Accepts,
}

/// Why a start is refused: one message per problem, each naming the setting or channel.
#[derive(Debug, PartialEq, Eq)]
pub struct Refused(pub Vec<String>);

impl fmt::Debug for Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Config")
            .field("bot_token", &"<redacted>")
            .field("app_token", &"<redacted>")
            .field("channels", &self.channels)
            .field("state_dir", &self.state_dir)
            .field("post_files", &self.post_files)
            .finish()
    }
}

/// A channel name is 1 to 40 lowercase letters, digits and `-`, and starts with a letter or digit:
/// ikigai-core reads a capability scope that starts with `-` as an exclusion, which nobody holds.
fn valid_name(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && !name.starts_with('-')
        && name.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// The prefix of a channel's keys: its name uppercased, with `-` changed to `_`.
fn key_prefix(name: &str) -> String {
    format!("SLACK_CHANNEL_{}", name.to_ascii_uppercase().replace('-', "_"))
}

/// Reads a `KEY=VALUE` file: one setting per line, `#` comments and blank lines skipped, an
/// optional `export ` before the key, and matching quotes around the value removed.
pub fn parse_file(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|line| {
            let line = line.strip_prefix("export ").unwrap_or(line);
            let (key, value) = line.split_once('=')?;
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| value.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
                .unwrap_or(value);
            Some((key.trim().to_owned(), value.to_owned()))
        })
        .collect()
}

impl Config {
    /// The files each channel accepts, by channel name: only the channels that declare both
    /// types and a limit. A channel with none is absent, and the inbox refuses its files.
    pub fn file_accepts(&self) -> Vec<(String, Accepts)> {
        self.channels
            .iter()
            .filter(|c| !c.file_types.is_empty())
            .filter_map(|c| {
                let max_bytes = c.file_max_bytes?;
                Some((c.name.clone(), Accepts { types: c.file_types.clone(), max_bytes }))
            })
            .collect()
    }

    /// Resolves the configuration: `env` overrides `file` for each name, and an empty value
    /// counts as absent. Every problem is reported, not just the first.
    pub fn resolve(
        file: &BTreeMap<String, String>,
        env: impl Fn(&str) -> Option<String>,
    ) -> Result<Config, Refused> {
        let value = |name: &str| {
            env(name)
                .or_else(|| file.get(name).cloned())
                .filter(|value| !value.is_empty())
        };
        let mut problems: Vec<String> = Vec::new();
        for (name, replacement) in RETIRED {
            if value(name).is_some() {
                problems.push(format!("{name} is retired; use {replacement}"));
            }
        }
        for name in [BOT_TOKEN, APP_TOKEN, STATE_DIR] {
            if value(name).is_none() {
                problems.push(format!("{name} is missing"));
            }
        }
        let names: Vec<String> = value(CHANNELS)
            .unwrap_or_default()
            .split(',')
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        if names.is_empty() {
            problems.push(format!("{CHANNELS} is missing: declare at least one channel"));
        }
        let mut channels: Vec<ChannelConfig> = Vec::new();
        for name in names {
            if !valid_name(&name) {
                problems.push(format!(
                    "channel name {name:?} in {CHANNELS} is invalid: use 1 to 40 lowercase letters, digits and -, \
                     starting with a letter or digit"
                ));
                continue;
            }
            if channels.iter().any(|channel| channel.name == name) {
                problems.push(format!("channel {name} is declared twice in {CHANNELS}"));
                continue;
            }
            let prefix = key_prefix(&name);
            let id = value(&format!("{prefix}_ID")).unwrap_or_default().trim().to_owned();
            if id.is_empty() {
                problems.push(format!("channel {name} has no id: set {prefix}_ID"));
            } else if !roc_slack_door::is_slack_channel_id(&id) {
                problems.push(format!(
                    "channel {name} has an id that is not a Slack channel id (upper-case letters \
                     and digits): fix {prefix}_ID"
                ));
            }
            let speakers: Vec<String> = value(&format!("{prefix}_SPEAKERS"))
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|user| !user.is_empty())
                .map(str::to_owned)
                .collect();
            if speakers.is_empty() {
                problems.push(format!("channel {name} has no speakers: set {prefix}_SPEAKERS"));
            }
            let file_types: Vec<String> = value(&format!("{prefix}_FILE_TYPES"))
                .unwrap_or_default()
                .split(',')
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect();
            for t in file_types.iter().filter(|t| !SNIFFABLE.contains(&t.as_str())) {
                problems.push(format!(
                    "channel {name} lists file type {t:?}, which ikigai-sniff can't detect: fix {prefix}_FILE_TYPES"
                ));
            }
            let limit_key = format!("{prefix}_FILE_MAX_BYTES");
            let limit = value(&limit_key);
            let file_max_bytes = limit.as_deref().and_then(|v| v.trim().parse::<u64>().ok()).filter(|n| *n > 0);
            if limit.is_some() && file_max_bytes.is_none() {
                problems.push(format!(
                    "channel {name} has a file size limit that is not a positive number of bytes: fix {limit_key}"
                ));
            } else if !file_types.is_empty() && limit.is_none() {
                problems.push(format!("channel {name} lists file types but no size limit: set {limit_key}"));
            }
            channels.push(ChannelConfig { name, id, speakers, file_types, file_max_bytes });
        }
        let post_types: Vec<String> = match value(POST_FILE_TYPES) {
            Some(listed) => listed
                .split(',')
                .map(|t| t.trim().to_ascii_lowercase())
                .filter(|t| !t.is_empty())
                .collect(),
            None => POSTABLE.map(str::to_owned).to_vec(),
        };
        for t in post_types.iter().filter(|t| !POSTABLE.contains(&t.as_str())) {
            problems.push(format!("{POST_FILE_TYPES} lists file type {t:?}, which the door can't detect: fix {POST_FILE_TYPES}"));
        }
        let post_limit = value(POST_FILE_MAX_BYTES);
        let post_max_bytes = match post_limit.as_deref() {
            Some(v) => v.trim().parse::<u64>().ok().filter(|n| *n > 0),
            None => Some(DEFAULT_POST_MAX_BYTES),
        };
        if post_max_bytes.is_none() {
            problems.push(format!("{POST_FILE_MAX_BYTES} is not a positive number of bytes: fix {POST_FILE_MAX_BYTES}"));
        }
        if !problems.is_empty() {
            return Err(Refused(problems));
        }
        Ok(Config {
            bot_token: value(BOT_TOKEN).unwrap_or_default(),
            app_token: value(APP_TOKEN).unwrap_or_default(),
            channels,
            state_dir: PathBuf::from(value(STATE_DIR).unwrap_or_default()),
            post_files: Accepts { types: post_types, max_bytes: post_max_bytes.unwrap_or_default() },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = "# settings\nROC_STATE_DIR=/state\nexport SLACK_BOT_TOKEN=\"xoxb-file\"\n\
        SLACK_APP_TOKEN='xapp-file'\nSLACK_CHANNELS=gonk-chat, fixme\n\
        SLACK_CHANNEL_GONK_CHAT_ID=C1\nSLACK_CHANNEL_GONK_CHAT_SPEAKERS=U1, U3\n\
        SLACK_CHANNEL_FIXME_ID=C2\nSLACK_CHANNEL_FIXME_SPEAKERS=U2\n";

    fn file_with(text: &str) -> BTreeMap<String, String> {
        parse_file(&format!("{GOOD}{text}"))
    }

    fn no_env(_: &str) -> Option<String> {
        None
    }

    fn refused(file: &BTreeMap<String, String>) -> Vec<String> {
        Config::resolve(file, no_env).unwrap_err().0
    }

    fn only(problems: Vec<String>) -> String {
        assert_eq!(problems.len(), 1, "{problems:?}");
        problems.into_iter().next().unwrap()
    }

    #[test]
    fn a_good_two_channel_configuration_resolves() {
        let config = Config::resolve(&file_with(""), no_env).unwrap();
        let expected = vec![
            ChannelConfig { name: "gonk-chat".into(), id: "C1".into(), speakers: vec!["U1".into(), "U3".into()], file_types: vec![], file_max_bytes: None },
            ChannelConfig { name: "fixme".into(), id: "C2".into(), speakers: vec!["U2".into()], file_types: vec![], file_max_bytes: None },
        ];
        assert_eq!(config.channels, expected);
        assert_eq!(config.bot_token, "xoxb-file");
        assert_eq!(config.app_token, "xapp-file");
        assert_eq!(config.state_dir, PathBuf::from("/state"));
    }

    #[test]
    fn the_environment_overrides_the_file() {
        let env = |name: &str| (name == "SLACK_CHANNEL_FIXME_ID").then(|| "C9".to_owned());
        let config = Config::resolve(&file_with(""), env).unwrap();
        assert_eq!(config.channels[1].id, "C9");
    }

    #[test]
    fn a_missing_app_token_stops_the_start_and_is_named() {
        let mut file = file_with("");
        file.remove(APP_TOKEN);
        assert_eq!(only(refused(&file)), "SLACK_APP_TOKEN is missing");
    }

    #[test]
    fn no_channels_stops_the_start() {
        let mut file = file_with("");
        file.remove(CHANNELS);
        assert!(only(refused(&file)).starts_with("SLACK_CHANNELS is missing"));
    }

    #[test]
    fn a_list_of_only_separators_stops_the_start() {
        let mut file = file_with("");
        file.insert(CHANNELS.to_owned(), " , ".to_owned());
        assert!(only(refused(&file)).starts_with("SLACK_CHANNELS is missing"));
    }

    #[test]
    fn a_bad_channel_name_stops_the_start() {
        for bad in ["Fixme", "fix_me", "fix.me", &"a".repeat(41)] {
            let mut file = file_with("");
            file.insert(CHANNELS.to_owned(), format!("gonk-chat,{bad}"));
            let problem = only(refused(&file));
            assert!(problem.contains("invalid") && problem.contains(bad), "{problem}");
        }
    }

    #[test]
    fn a_channel_name_starting_with_a_dash_stops_the_start_naming_the_setting() {
        let mut file = file_with("");
        file.insert(CHANNELS.to_owned(), "gonk-chat,-ops".to_owned());
        let problem = only(refused(&file));
        assert!(problem.contains("-ops") && problem.contains(CHANNELS) && problem.contains("invalid"), "{problem}");
        assert!(["0day", "a-", "a-b"].into_iter().all(valid_name));
    }

    #[test]
    fn a_repeated_channel_name_stops_the_start() {
        let mut file = file_with("");
        file.insert(CHANNELS.to_owned(), "fixme,gonk-chat,fixme".to_owned());
        assert_eq!(only(refused(&file)), "channel fixme is declared twice in SLACK_CHANNELS");
    }

    #[test]
    fn a_channel_with_no_id_stops_the_start_and_is_named() {
        let mut file = file_with("");
        file.remove("SLACK_CHANNEL_FIXME_ID");
        assert_eq!(only(refused(&file)), "channel fixme has no id: set SLACK_CHANNEL_FIXME_ID");
    }

    #[test]
    fn a_channel_id_of_only_whitespace_stops_the_start_and_is_named() {
        let expected = "channel fixme has no id: set SLACK_CHANNEL_FIXME_ID";
        let file = parse_file(&format!("{GOOD}SLACK_CHANNEL_FIXME_ID=\"   \"\n"));
        assert_eq!(only(refused(&file)), expected);
        let env = |name: &str| (name == "SLACK_CHANNEL_FIXME_ID").then(|| "   ".to_owned());
        assert_eq!(only(Config::resolve(&file_with(""), env).unwrap_err().0), expected);
    }

    #[test]
    fn a_channel_id_that_is_not_a_slack_channel_id_stops_the_start_and_is_named() {
        let expected = "channel fixme has an id that is not a Slack channel id (upper-case \
            letters and digits): fix SLACK_CHANNEL_FIXME_ID";
        let file = parse_file(&format!("{GOOD}SLACK_CHANNEL_FIXME_ID=\"C2\tx\"\n"));
        assert_eq!(only(refused(&file)), expected);
        for bad in ["C2\nx", "C2\rx", "C2\u{7f}", " C2\tx \n", "C2 x", "C2\u{2028}x", "c2"] {
            let env = |name: &str| (name == "SLACK_CHANNEL_FIXME_ID").then(|| bad.to_owned());
            assert_eq!(only(Config::resolve(&file_with(""), env).unwrap_err().0), expected, "{bad:?}");
        }
    }

    #[test]
    fn white_space_around_a_channel_id_is_trimmed_and_the_trimmed_id_starts() {
        for padded in ["\u{a0}C2", "C2\u{a0}", "\u{2028}C2", "C2\u{3000}", "\u{85}C2", "C2\t", " C2 "] {
            let env = |name: &str| (name == "SLACK_CHANNEL_FIXME_ID").then(|| padded.to_owned());
            let config = Config::resolve(&file_with(""), env).unwrap();
            assert_eq!(config.channels[1].id, "C2", "{padded:?}");
        }
    }

    #[test]
    fn a_channel_id_with_punctuation_or_a_lower_case_letter_stops_the_start() {
        for bad in ["C1-X", "C1#X", "C1.X", "C1:X", "C1_X", "C1x", "-C1", "C1!"] {
            let env = |name: &str| (name == "SLACK_CHANNEL_FIXME_ID").then(|| bad.to_owned());
            let problem = only(Config::resolve(&file_with(""), env).unwrap_err().0);
            assert!(problem.contains("not a Slack channel id"), "{bad:?}: {problem}");
        }
    }

    #[test]
    fn a_channel_with_no_speakers_stops_the_start_and_is_named() {
        let mut file = file_with("");
        file.insert("SLACK_CHANNEL_FIXME_SPEAKERS".to_owned(), " , ".to_owned());
        let problem = only(refused(&file));
        assert_eq!(problem, "channel fixme has no speakers: set SLACK_CHANNEL_FIXME_SPEAKERS");
    }

    #[test]
    fn each_retired_setting_is_refused_by_name() {
        for name in ["SLACK_CHANNEL", "SLACK_ALLOWED_USERS", "ROC_INBOX_SPACE"] {
            let problem = only(refused(&file_with(&format!("{name}=x\n"))));
            assert!(problem.starts_with(&format!("{name} is retired")), "{problem}");
        }
    }

    #[test]
    fn every_problem_is_named_not_just_the_first() {
        let problems = refused(&BTreeMap::new());
        assert_eq!(problems.len(), 4, "{problems:?}");
    }

    const IMAGES: &str = "SLACK_CHANNEL_FIXME_FILE_TYPES=image/png, image/jpeg,image/gif,image/webp\n";

    #[test]
    fn a_channel_lists_its_file_types_and_limit() {
        let file = file_with(&format!("{IMAGES}SLACK_CHANNEL_FIXME_FILE_MAX_BYTES=10485760\n"));
        let config = Config::resolve(&file, no_env).unwrap();
        assert_eq!(config.channels[1].file_types.len(), 4);
        assert_eq!(config.channels[1].file_max_bytes, Some(10_485_760));
        assert!(config.channels[0].file_types.is_empty());
    }

    #[test]
    fn a_declared_channel_yields_its_accepts_and_an_undeclared_one_none() {
        let file = file_with(&format!("{IMAGES}SLACK_CHANNEL_FIXME_FILE_MAX_BYTES=10485760\n"));
        let accepts = Config::resolve(&file, no_env).unwrap().file_accepts();
        let types = ["image/png", "image/jpeg", "image/gif", "image/webp"].map(String::from).to_vec();
        assert_eq!(accepts, vec![("fixme".to_owned(), Accepts { types, max_bytes: 10_485_760 })]);
        assert!(Config::resolve(&file_with(""), no_env).unwrap().file_accepts().is_empty());
    }

    #[test]
    fn a_list_with_no_limit_stops_the_start_naming_the_channel() {
        let problem = only(refused(&file_with(IMAGES)));
        assert_eq!(problem, "channel fixme lists file types but no size limit: set SLACK_CHANNEL_FIXME_FILE_MAX_BYTES");
    }

    #[test]
    fn a_bad_limit_stops_the_start() {
        for bad in ["0", "10MB", "-1"] {
            let problem = only(refused(&file_with(&format!("{IMAGES}SLACK_CHANNEL_FIXME_FILE_MAX_BYTES={bad}\n"))));
            assert!(problem.contains("fixme") && problem.contains("positive number"), "{problem}");
        }
    }

    #[test]
    fn a_type_that_cannot_be_detected_stops_the_start_naming_it() {
        let file = file_with("SLACK_CHANNEL_FIXME_FILE_TYPES=image/png,text/html\nSLACK_CHANNEL_FIXME_FILE_MAX_BYTES=5\n");
        let problem = only(refused(&file));
        assert!(problem.contains("text/html") && problem.contains("fixme"), "{problem}");
    }

    /// Spec `configuration`, "The defaults": images, PDF and MP4 up to 10 MB, whatever a channel
    /// takes.
    #[test]
    fn unset_outgoing_settings_post_images_pdf_and_mp4_up_to_ten_megabytes() {
        let config = Config::resolve(&file_with(""), no_env).unwrap();
        let types = ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf", "video/mp4"].map(String::from).to_vec();
        assert_eq!(config.post_files, Accepts { types, max_bytes: 10_485_760 });
        assert!(config.channels.iter().all(|c| c.file_types.is_empty()));
    }

    #[test]
    fn the_outgoing_settings_are_read_and_independent_of_a_channels_intake() {
        let file = file_with(&format!(
            "{IMAGES}SLACK_CHANNEL_FIXME_FILE_MAX_BYTES=100\nSLACK_POST_FILE_TYPES=Application/PDF, image/png\n\
             SLACK_POST_FILE_MAX_BYTES=2048\n"
        ));
        let config = Config::resolve(&file, no_env).unwrap();
        let types = ["application/pdf", "image/png"].map(String::from).to_vec();
        assert_eq!(config.post_files, Accepts { types, max_bytes: 2048 });
        assert_eq!(config.channels[1].file_max_bytes, Some(100));
    }

    /// Spec `configuration`, "A host that leaves video out".
    #[test]
    fn a_host_list_without_video_refuses_an_mp4() {
        let config = Config::resolve(&file_with("SLACK_POST_FILE_TYPES=image/png,application/pdf\n"), no_env).unwrap();
        let mp4 = b"\0\0\0\x20ftypisom\0\0\x02\0isomiso2avc1mp41";
        let refused = roc_slack_door::check_post(mp4, &config.post_files);
        assert_eq!(refused, Err(roc_slack_door::Refusal::FileTypeRefused));
    }

    /// Spec `configuration`, "A type the sniffer can't detect".
    #[test]
    fn an_outgoing_type_that_cannot_be_detected_stops_the_start_naming_the_setting_and_type() {
        let problem = only(refused(&file_with("SLACK_POST_FILE_TYPES=image/png,application/zip\n")));
        assert!(problem.contains("SLACK_POST_FILE_TYPES") && problem.contains("application/zip"), "{problem}");
    }

    #[test]
    fn a_bad_outgoing_limit_stops_the_start_naming_the_setting() {
        for bad in ["0", "10MB", "-1", " "] {
            let env = |name: &str| (name == POST_FILE_MAX_BYTES).then(|| bad.to_owned());
            let problem = only(Config::resolve(&file_with(""), env).unwrap_err().0);
            assert!(problem.contains("SLACK_POST_FILE_MAX_BYTES") && problem.contains("positive number"), "{problem}");
        }
    }

    #[test]
    fn pdf_is_still_refused_in_a_channels_intake_list() {
        let file = file_with("SLACK_CHANNEL_FIXME_FILE_TYPES=application/pdf\nSLACK_CHANNEL_FIXME_FILE_MAX_BYTES=5\n");
        let problem = only(refused(&file));
        assert!(problem.contains("application/pdf") && problem.contains("SLACK_CHANNEL_FIXME_FILE_TYPES"), "{problem}");
    }

    #[test]
    fn debug_never_prints_a_token() {
        let config = Config::resolve(&file_with(""), no_env).unwrap();
        let shown = format!("{config:?}");
        assert!(!shown.contains("xoxb-file"));
        assert!(!shown.contains("xapp-file"));
        assert!(shown.contains("redacted"));
    }
}
