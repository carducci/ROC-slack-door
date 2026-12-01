//! Posting a file into a thread: the checks on its bytes before anything is kept.
//!
//! The outgoing types and limit are the host's, for every channel, and independent of what a
//! channel accepts from people. The type is sniffed from the bytes alone; a name never decides it.

use crate::{sniff_post, Accepts, Refusal};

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
    use crate::POSTABLE;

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
    fn a_type_the_host_left_out_is_refused() {
        let accepts = Accepts { types: vec!["application/pdf".to_owned()], ..defaults() };
        assert_eq!(check_post(PNG, &accepts), Err(Refusal::FileTypeRefused));
    }
}
