//! The files the door has posted, by channel, thread key and content, so the same bytes in the
//! same thread post once.
//!
//! Each channel's record is `files/{channel}.posted.tsv` under the state directory, beside its
//! index, one line per post: the thread key, `b3:{hex}`, Slack's id for the file and the Unix time,
//! tab separated. A line is appended and synced after Slack completes the upload and before the
//! post is answered; every record is read when the door starts. A crash between the two can post
//! the same bytes twice once (design D4); its line, if half written, is the last one and has no
//! line break, and is read as no post and cut from the file, so the next line starts clean.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use ikigai_core::ContentId;

use crate::check_key;

const SUFFIX: &str = ".posted.tsv";

/// Every channel's record of what it posted, held in memory and appended to on disk.
#[derive(Debug)]
pub struct Posted {
    dir: PathBuf,
    /// By channel name: each (thread key, content address) posted there.
    held: BTreeMap<String, BTreeSet<(String, String)>>,
}

fn invalid(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

fn corrupt(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

/// A channel name as the file index takes one: letters, digits, `-` and `_`.
fn valid_channel(channel: &str) -> bool {
    !channel.is_empty()
        && channel.len() <= 80
        && channel.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Posted {
    /// Reads every record under `state_dir/files`, making the directory if it is not there.
    pub fn open(state_dir: &Path) -> io::Result<Posted> {
        let dir = state_dir.join("files");
        fs::create_dir_all(&dir)?;
        let mut held: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
        for entry in fs::read_dir(&dir)? {
            let name = entry?.file_name().to_string_lossy().into_owned();
            let Some(channel) = name.strip_suffix(SUFFIX).filter(|c| valid_channel(c)) else {
                continue;
            };
            let text = fs::read_to_string(dir.join(&name))?;
            let posts = held.entry(channel.to_owned()).or_default();
            let complete = text.rsplit_once('\n').map_or("", |(lines, _)| lines);
            let whole = text.rfind('\n').map_or(0, |at| at + 1);
            if whole < text.len() {
                let file = OpenOptions::new().write(true).open(dir.join(&name))?;
                file.set_len(whole as u64)?;
                file.sync_all()?;
            }
            for line in complete.split('\n').filter(|l| !l.is_empty()) {
                let fields: Vec<&str> = line.split('\t').collect();
                let [key, id, file, time] = fields.as_slice() else {
                    return Err(corrupt(format!("bad line in {name}: {line:?}")));
                };
                let well_formed = check_key(key).is_ok()
                    && ContentId::parse(id).is_ok()
                    && valid_file(file)
                    && time.parse::<u64>().is_ok();
                if !well_formed {
                    return Err(corrupt(format!("bad line in {name}: {line:?}")));
                }
                posts.insert(((*key).to_owned(), (*id).to_owned()));
            }
        }
        Ok(Posted { dir, held })
    }

    /// Whether `channel` has posted the bytes `id` in the thread `key`.
    pub fn contains(&self, channel: &str, key: &str, id: &ContentId) -> bool {
        self.held.get(channel).is_some_and(|posts| posts.contains(&(key.to_owned(), id.to_string())))
    }

    /// Records that `channel` posted the bytes `id` in the thread `key` as Slack's file `file`, at
    /// `time` (Unix seconds): appended and synced, then held. Refuses a field that can't be one
    /// line of the record and read back the same.
    pub fn record(&mut self, channel: &str, key: &str, id: &ContentId, file: &str, time: u64) -> io::Result<()> {
        if !valid_channel(channel) {
            return Err(invalid(format!("a channel name that can't name a record: {channel:?}")));
        }
        if check_key(key).is_err() || !valid_file(file) {
            return Err(invalid(format!("a key or file id that can't be a record line: {key:?}, {file:?}")));
        }
        let path = self.dir.join(format!("{channel}{SUFFIX}"));
        let mut out = OpenOptions::new().create(true).append(true).open(path)?;
        out.write_all(format!("{key}\t{id}\t{file}\t{time}\n").as_bytes())?;
        out.sync_all()?;
        self.held.entry(channel.to_owned()).or_default().insert((key.to_owned(), id.to_string()));
        Ok(())
    }
}

/// Slack's id for a file: letters and digits.
fn valid_file(file: &str) -> bool {
    !file.is_empty() && file.chars().all(|c| c.is_ascii_alphanumeric())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("posted-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_post_is_recorded_by_channel_thread_and_content_and_read_after_a_restart() {
        let dir = temp_dir("restart");
        let id = ContentId::of(b"png");
        let mut posted = Posted::open(&dir).unwrap();
        assert!(!posted.contains("fixme", "mago-1680", &id));
        posted.record("fixme", "mago-1680", &id, "F0001", 1_795_958_160).unwrap();
        assert!(posted.contains("fixme", "mago-1680", &id));
        let text = fs::read_to_string(dir.join("files/fixme.posted.tsv")).unwrap();
        assert_eq!(text, format!("mago-1680\t{id}\tF0001\t1795958160\n"));
        let reopened = Posted::open(&dir).unwrap();
        assert!(reopened.contains("fixme", "mago-1680", &id));
        assert!(!reopened.contains("fixme", "mago-1700", &id), "another thread");
        assert!(!reopened.contains("gonk-chat", "mago-1680", &id), "another channel");
        assert!(!reopened.contains("fixme", "mago-1680", &ContentId::of(b"other")), "other bytes");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_half_written_last_line_is_no_post_and_a_bad_whole_line_stops_the_read() {
        let dir = temp_dir("torn");
        let id = ContentId::of(b"png");
        fs::create_dir_all(dir.join("files")).unwrap();
        fs::write(dir.join("files/fixme.posted.tsv"), format!("a\t{id}\tF1\t1\nb\t{id}\tF")).unwrap();
        let posted = Posted::open(&dir).unwrap();
        assert!(posted.contains("fixme", "a", &id));
        assert!(!posted.contains("fixme", "b", &id));
        fs::write(dir.join("files/fixme.posted.tsv"), format!("a\t{id}\n")).unwrap();
        assert_eq!(Posted::open(&dir).unwrap_err().kind(), io::ErrorKind::InvalidData);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_field_that_cannot_be_a_line_is_refused_and_nothing_is_written() {
        let dir = temp_dir("refused");
        let id = ContentId::of(b"png");
        let mut posted = Posted::open(&dir).unwrap();
        assert!(posted.record("../x", "k", &id, "F1", 1).is_err());
        assert!(posted.record("fixme", "a\tb", &id, "F1", 1).is_err());
        assert!(posted.record("fixme", "k", &id, "F1\n", 1).is_err());
        assert!(!dir.join("files/fixme.posted.tsv").exists());
        let _ = fs::remove_dir_all(&dir);
    }
}
