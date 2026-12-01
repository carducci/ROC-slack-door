//! Review of PR #174 (door-files-out), round 1: the record of posted files.

use std::fs;
use std::path::PathBuf;

use ikigai_core::ContentId;
use roc_slack_door::Posted;

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("posted-review-pr174-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("files")).unwrap();
    dir
}

/// `posted.rs` reads a half-written last line (a crash mid-append, design D4) as no post, and the
/// door starts. The next post is appended straight after the torn bytes, so the two run together
/// into one line of seven fields, and the start after that is refused as a corrupt record: the
/// door (which opens the record with `expect`) no longer starts at all.
#[test]
fn a_post_after_a_torn_last_line_still_reads_back_after_the_next_restart() {
    let dir = temp_dir("torn-then-append");
    let shot = ContentId::of(b"shot");
    let mockup = ContentId::of(b"mockup");
    fs::write(dir.join("files/fixme.posted.tsv"), format!("a\t{shot}\tF1\t1\nb\t{shot}\tF")).unwrap();
    let mut posted = Posted::open(&dir).expect("a torn last line is read as no post");
    posted.record("fixme", "c", &mockup, "F2", 2).unwrap();
    let reopened = Posted::open(&dir).expect("the record still reads after the restart that follows");
    assert!(reopened.contains("fixme", "a", &shot));
    assert!(reopened.contains("fixme", "c", &mockup), "the post made after the torn line is remembered");
    let _ = fs::remove_dir_all(&dir);
}
