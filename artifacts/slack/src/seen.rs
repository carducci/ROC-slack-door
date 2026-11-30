//! The watermarks: for each declared channel, the newest message time the door has heard live or
//! read in a catch-up, kept in `seen.tsv` in the state directory as the channel's Slack id, a tab
//! and the time. A catch-up reads what came after it. A catch-up that stopped with older messages
//! unread adds its resume point, as two more tab-separated times (see [`Resume`]). A thread scan
//! that stopped at the bound adds `scan` and its scan point, two more times (see [`Scan`]).

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::{is_slack_ts, parse_ts};

/// The file in the state directory that holds the watermarks.
const SEEN_FILE: &str = "seen.tsv";

/// How far back a catch-up reads at most: a watermark older than this is read as this long ago.
pub const MAX_CATCH_UP_SECS: u64 = 7 * 24 * 60 * 60;

/// The watermarks, by channel id, and whether one has moved since they were last saved.
#[derive(Debug)]
pub(crate) struct Seen {
    state_dir: PathBuf,
    marks: BTreeMap<String, String>,
    /// The resume points, by channel id.
    resume: BTreeMap<String, Resume>,
    /// The scan points, by channel id.
    scan: BTreeMap<String, Scan>,
    moved: bool,
    /// The channels whose last catch-up stopped before it was done. Their watermarks stay where
    /// the catch-up left them, so the next one reads what it missed.
    held: BTreeSet<String>,
}

/// Where a catch-up that stopped with older messages unread left a channel: what was said after
/// the watermark and before `from` is unread, and the top-level messages from `from` to `top` were
/// read and decided on. The next catch-up reads history before `from` (Slack's `latest`), and once
/// that reaches the watermark, the watermark moves to `top`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Resume {
    pub(crate) from: String,
    pub(crate) top: String,
}

/// Where a thread scan that stopped at the bound left a channel: the history before `from` (Slack's
/// `latest`) is not yet scanned for threads with a reply after `after`, the watermark the scan
/// read after. The next catch-up scans on from there before it scans below the watermark again.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Scan {
    pub(crate) from: String,
    pub(crate) after: String,
}

/// The field in `seen.tsv` before a scan point's two times.
const SCAN_TAG: &str = "scan";

/// `secs` as a Slack timestamp: `1700000000.000000`.
pub(crate) fn ts_at(secs: u64) -> String {
    format!("{secs}.000000")
}

impl Seen {
    /// The watermarks kept in `state_dir`; none when the file is not there. A line that is not a
    /// channel id, a tab and a Slack timestamp, then perhaps a tab and a resume point, is refused,
    /// as the thread map refuses one.
    pub(crate) fn open(state_dir: &Path) -> io::Result<Self> {
        let text = match fs::read_to_string(state_dir.join(SEEN_FILE)) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let mut marks = BTreeMap::new();
        let mut resume = BTreeMap::new();
        let mut scan = BTreeMap::new();
        let times = |times: &[&str]| times.len() == 2 && times.iter().all(|t| is_slack_ts(t));
        for line in text.lines().filter(|line| !line.is_empty()) {
            let fields: Vec<&str> = line.split('\t').collect();
            let (points, scanned) = match fields.iter().position(|f| *f == SCAN_TAG) {
                Some(at) => (&fields[..at], Some(&fields[at + 1..])),
                None => (&fields[..], None),
            };
            match points {
                [channel, ts, rest @ ..]
                    if !channel.is_empty()
                        && is_slack_ts(ts)
                        && (rest.is_empty() || times(rest))
                        && scanned.map_or(true, times) =>
                {
                    marks.insert((*channel).to_owned(), (*ts).to_owned());
                    if let [from, top] = rest {
                        let point = Resume { from: (*from).to_owned(), top: (*top).to_owned() };
                        resume.insert((*channel).to_owned(), point);
                    }
                    if let Some([from, after]) = scanned {
                        let point = Scan { from: (*from).to_owned(), after: (*after).to_owned() };
                        scan.insert((*channel).to_owned(), point);
                    }
                }
                _ => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("{SEEN_FILE}: not a channel and a time: {line:?}"),
                    ))
                }
            }
        }
        Ok(Seen {
            state_dir: state_dir.to_owned(),
            marks,
            resume,
            scan,
            moved: false,
            held: BTreeSet::new(),
        })
    }

    /// The watermark of `channel`, when it has one.
    pub(crate) fn get(&self, channel: &str) -> Option<&str> {
        self.marks.get(channel).map(String::as_str)
    }

    /// The resume point of `channel`, when its last catch-up left older messages unread.
    pub(crate) fn resume_point(&self, channel: &str) -> Option<&Resume> {
        self.resume.get(channel)
    }

    /// Sets or clears the resume point of `channel`. It is saved with the watermarks, and only
    /// for a channel that has a watermark.
    pub(crate) fn set_resume_point(&mut self, channel: &str, point: Option<Resume>) {
        if self.resume.get(channel) == point.as_ref() {
            return;
        }
        match point {
            Some(point) => self.resume.insert(channel.to_owned(), point),
            None => self.resume.remove(channel),
        };
        self.moved = true;
    }

    /// The scan point of `channel`, when its last thread scan stopped at the bound.
    pub(crate) fn scan_point(&self, channel: &str) -> Option<&Scan> {
        self.scan.get(channel)
    }

    /// Sets or clears the scan point of `channel`, saved as a resume point is.
    pub(crate) fn set_scan_point(&mut self, channel: &str, point: Option<Scan>) {
        if self.scan.get(channel) == point.as_ref() {
            return;
        }
        match point {
            Some(point) => self.scan.insert(channel.to_owned(), point),
            None => self.scan.remove(channel),
        };
        self.moved = true;
    }

    /// Holds the watermark of `channel` where it is, or lets it move again.
    pub(crate) fn hold(&mut self, channel: &str, held: bool) {
        if held {
            self.held.insert(channel.to_owned());
        } else {
            self.held.remove(channel);
        }
    }

    /// Moves the watermark of `channel` to `ts` when `ts` is a Slack timestamp newer than it and
    /// the watermark is not held; never back.
    pub(crate) fn raise(&mut self, channel: &str, ts: &str) {
        if !is_slack_ts(ts) || self.held.contains(channel) {
            return;
        }
        let newer = self.marks.get(channel).map_or(true, |mark| parse_ts(ts) > parse_ts(mark));
        if newer {
            self.marks.insert(channel.to_owned(), ts.to_owned());
            self.moved = true;
        }
    }

    /// Writes the watermarks to a temporary file, synced, and renames it over the old one, so a
    /// crash leaves either the old watermarks or the new ones. Nothing is written when none moved.
    pub(crate) fn save(&mut self) -> io::Result<()> {
        if !self.moved {
            return Ok(());
        }
        let tmp = self.state_dir.join("seen.tsv.tmp");
        let mut file = fs::File::create(&tmp)?;
        for (channel, ts) in &self.marks {
            write!(file, "{channel}\t{ts}")?;
            if let Some(Resume { from, top }) = self.resume.get(channel) {
                write!(file, "\t{from}\t{top}")?;
            }
            if let Some(Scan { from, after }) = self.scan.get(channel) {
                write!(file, "\t{SCAN_TAG}\t{from}\t{after}")?;
            }
            writeln!(file)?;
        }
        file.sync_all()?;
        fs::rename(tmp, self.state_dir.join(SEEN_FILE))?;
        self.moved = false;
        Ok(())
    }
}
