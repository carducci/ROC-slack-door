//! Posting a file into a thread: the checks on its bytes before anything is kept.
//!
//! The outgoing types and limit are the host's, for every channel, and independent of what a
//! channel accepts from people. The type is sniffed from the bytes alone; a name never decides it.

use crate::{sniff_post, Accepts, Refusal, SlackTransport, TransportError};

/// Slack's external upload of `bytes`, shown as `name`, into the channel with Slack id `channel`:
/// a reply in `thread` when one is given, a new message otherwise. Returns Slack's id for the file
/// and the timestamp of the message that carries it, when Slack told it. A step that fails stops
/// the upload there and is answered as Slack answered it.
pub fn upload<T: SlackTransport>(
    transport: &mut T,
    channel: &str,
    thread: Option<&str>,
    name: &str,
    bytes: &[u8],
) -> Result<(String, Option<String>), TransportError> {
    let (url, file) = transport.upload_url(name, bytes.len() as u64)?;
    transport.upload_bytes(&url, bytes)?;
    let ts = transport.complete_upload(&file, name, channel, thread)?;
    Ok((file, ts))
}

/// The media type of an outgoing file, sniffed from `bytes`, once it is one `accepts` lists and
/// within its limit; otherwise `file-too-large` or `file-type-refused`.
pub fn check_post(bytes: &[u8], accepts: &Accepts) -> Result<&'static str, Refusal> {
    if bytes.len() as u64 > accepts.max_bytes {
        return Err(Refusal::FileTooLarge);
    }
    sniff_post(bytes)
        .filter(|t| accepts.types.iter().any(|a| a == t))
        .ok_or(Refusal::FileTypeRefused)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FakeSlack, UploadStep, POSTABLE};

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";

    fn defaults() -> Accepts {
        Accepts { types: POSTABLE.map(str::to_owned).to_vec(), max_bytes: 10_485_760 }
    }

    #[test]
    fn an_image_or_a_pdf_within_the_limit_is_posted_as_its_sniffed_type() {
        assert_eq!(check_post(PNG, &defaults()), Ok("image/png"));
        assert_eq!(check_post(b"%PDF-1.7\n", &defaults()), Ok("application/pdf"));
    }

    #[test]
    fn an_executable_is_refused_whatever_it_is_called() {
        assert_eq!(check_post(b"\x7fELF\x02\x01\x01\0", &defaults()), Err(Refusal::FileTypeRefused));
        assert_eq!(Refusal::FileTypeRefused.code(), "file-type-refused");
    }

    #[test]
    fn one_byte_over_the_limit_is_too_large() {
        let accepts = Accepts { max_bytes: PNG.len() as u64, ..defaults() };
        assert_eq!(check_post(PNG, &accepts), Ok("image/png"));
        let mut over = PNG.to_vec();
        over.push(0);
        assert_eq!(check_post(&over, &accepts), Err(Refusal::FileTooLarge));
        assert_eq!(Refusal::FileTooLarge.code(), "file-too-large");
    }

    #[test]
    fn an_upload_asks_for_a_url_sends_the_bytes_then_completes_it_in_the_thread() {
        let mut slack = FakeSlack::new();
        let root = slack.post("C2", None, "Opening").unwrap();
        let (file, ts) = upload(&mut slack, "C2", Some(&root), "mockup.png", PNG).unwrap();
        assert_eq!(
            slack.upload_calls(),
            [
                format!("files.getUploadURLExternal mockup.png {}", PNG.len()),
                format!("POST https://files.slack.com/upload/v1/{file}"),
                format!("files.completeUploadExternal {file}"),
            ]
        );
        let up = &slack.uploads()[0];
        assert_eq!((up.channel.as_str(), up.thread.as_deref(), up.title.as_str()), ("C2", Some(root.as_str()), "mockup.png"));
        assert_eq!((up.bytes.as_slice(), Some(up.ts.clone())), (PNG, ts));
        let thread = slack.replies("C2", &root, None).unwrap();
        assert_eq!(thread[1].files[0].id, file, "the file is a reply in the thread");
    }

    #[test]
    fn an_upload_with_no_thread_is_a_new_message() {
        let mut slack = FakeSlack::new();
        let (_, ts) = upload(&mut slack, "C1", None, "a.png", PNG).unwrap();
        assert_eq!(slack.uploads()[0].thread, None);
        assert!(ts.is_some_and(|ts| crate::is_slack_ts(&ts)));
    }

    #[test]
    fn a_failed_step_stops_the_upload_and_shares_nothing() {
        for (step, calls) in [(UploadStep::Url, 1), (UploadStep::Bytes, 2), (UploadStep::Complete, 3)] {
            let mut slack = FakeSlack::new();
            let busy = TransportError::RateLimited { retry_after_secs: 3 };
            slack.fail_upload_step(step, busy.clone());
            assert_eq!(upload(&mut slack, "C1", None, "a.png", PNG), Err(busy), "{step:?}");
            assert_eq!(slack.upload_calls().len(), calls, "{step:?}: nothing is sent after the failed step");
            assert!(slack.uploads().is_empty(), "{step:?}");
        }
    }

    #[test]
    fn a_type_the_host_left_out_is_refused() {
        let accepts = Accepts { types: vec!["application/pdf".to_owned()], ..defaults() };
        assert_eq!(check_post(PNG, &accepts), Err(Refusal::FileTypeRefused));
    }
}
