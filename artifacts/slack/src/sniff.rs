//! A file's media type, decided from its leading bytes alone. A filename and the type Slack
//! reports are never asked.
//!
//! The signatures come from `ikigai-sniff`, narrowed to the image types a channel may list:
//! anything else it answers (text, JSON, PDF, `application/octet-stream`) has no type here and
//! is refused. ikigai-sniff 0.6 has no WebP signature, so that one is checked here until it does.
//! An outgoing file may also be a PDF (`sniff_post`), known by its `%PDF-` signature, or an MP4,
//! known by its `ftyp` box and brand.

/// The media types `sniff` can confirm.
pub const SNIFFABLE: [&str; 4] = ["image/png", "image/jpeg", "image/gif", "image/webp"];

/// The media types an outgoing file may be: the image types, PDF and MP4. A channel's intake list
/// is still held to `SNIFFABLE`.
pub const POSTABLE: [&str; 6] = ["image/png", "image/jpeg", "image/gif", "image/webp", "application/pdf", "video/mp4"];

/// The media type `bytes` begin as, if it is one of `SNIFFABLE`.
pub fn sniff(bytes: &[u8]) -> Option<&'static str> {
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some("image/webp");
    }
    let media = ikigai_sniff::sniff(bytes);
    SNIFFABLE.into_iter().find(|t| *t == media)
}

/// The major brands of an ISO base media `ftyp` box that make it an MP4. QuickTime (`qt  `),
/// audio-only `M4A ` and HEIC (`heic`, `mif1`) share the box and are not on it.
const MP4_BRANDS: [&[u8; 4]; 8] = [b"isom", b"iso2", b"iso4", b"iso5", b"iso6", b"mp41", b"mp42", b"avc1"];

/// The media type an outgoing file's `bytes` begin as, if it is one of `POSTABLE`: what `sniff`
/// confirms, PDF by its `%PDF-` signature, or MP4 by an `ftyp` box at byte 4 with an MP4 brand.
/// `sniff` is asked first, so bytes intake calls an image are that image going out too.
pub fn sniff_post(bytes: &[u8]) -> Option<&'static str> {
    if let Some(image) = sniff(bytes) {
        return Some(image);
    }
    if bytes.starts_with(b"%PDF-") {
        return Some("application/pdf");
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" && MP4_BRANDS.iter().any(|b| &bytes[8..12] == *b) {
        return Some("video/mp4");
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_image_type_is_known_by_its_signature() {
        assert_eq!(sniff(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("image/png"));
        assert_eq!(sniff(b"\xff\xd8\xff\xe0\0\x10JFIF"), Some("image/jpeg"));
        assert_eq!(sniff(b"GIF89a\x01\0\x01\0"), Some("image/gif"));
        assert_eq!(sniff(b"RIFF\x24\0\0\0WEBPVP8 "), Some("image/webp"));
    }

    #[test]
    fn an_executable_or_anything_else_has_no_type() {
        assert_eq!(sniff(b"MZ\x90\0\x03\0\0\0"), None, "a Windows executable");
        assert_eq!(sniff(b"\x7fELF\x02\x01\x01\0"), None, "an ELF executable");
        assert_eq!(sniff(b"<html><body>sign in</body></html>"), None);
        assert_eq!(sniff(b"\x89PNG"), None, "a truncated signature");
        assert_eq!(sniff(b"RIFF\0\0\0\0WAVE"), None, "a RIFF that is not WebP");
        assert_eq!(sniff(b""), None);
    }

    #[test]
    fn an_outgoing_pdf_is_known_by_its_signature_and_intake_still_refuses_it() {
        let pdf = b"%PDF-1.7\n%\xe2\xe3\xcf\xd3\n1 0 obj";
        assert_eq!(sniff_post(pdf), Some("application/pdf"));
        assert_eq!(sniff(pdf), None, "intake narrows to the image types");
        assert_eq!(sniff_post(b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"), Some("image/png"));
        assert_eq!(sniff_post(b"%PDF"), None, "a truncated signature");
        assert_eq!(sniff_post(b"\x7fELF\x02\x01\x01\0report.pdf"), None);
        assert_eq!(sniff_post(b"PK\x03\x04"), None, "a zip");
    }

    #[test]
    fn an_outgoing_mp4_is_known_by_its_ftyp_brand_and_intake_still_refuses_it() {
        for brand in ["isom", "iso2", "iso4", "iso5", "iso6", "mp41", "mp42", "avc1"] {
            let mp4 = [&b"\0\0\0\x20ftyp"[..], brand.as_bytes(), b"\0\0\x02\0isomiso2avc1mp41"].concat();
            assert_eq!(sniff_post(&mp4), Some("video/mp4"), "{brand}");
            assert_eq!(sniff(&mp4), None, "{brand}: intake narrows to the image types");
        }
        for brand in ["qt  ", "M4A ", "heic", "mif1", "iso3", "3gp4"] {
            let other = [&b"\0\0\0\x18ftyp"[..], brand.as_bytes(), b"\0\0\0\0"].concat();
            assert_eq!(sniff_post(&other), None, "{brand:?} shares the box but is not an MP4");
        }
        assert_eq!(sniff_post(b"\0\0\0\x18fty"), None, "a truncated box");
        assert_eq!(sniff_post(b"\0\0\0\x18ftyp"), None, "a bare ftyp with no brand");
        assert_eq!(sniff_post(b"\0\0\0\x18ftypiso"), None, "a truncated brand");
        assert_eq!(sniff_post(b"\0\0\0\x18moovisom"), None, "a box that is not ftyp");
    }

    #[test]
    fn every_outgoing_type_it_confirms_is_postable() {
        let mp4 = b"\0\0\0\x20ftypisom\0\0\x02\0";
        for bytes in [&b"\x89PNG\r\n\x1a\n"[..], b"\xff\xd8\xff", b"GIF87a", b"RIFF0000WEBP", b"%PDF-1.4", mp4] {
            assert!(POSTABLE.contains(&sniff_post(bytes).unwrap()));
        }
    }

    #[test]
    fn every_type_it_confirms_is_listed() {
        for bytes in [&b"\x89PNG\r\n\x1a\n"[..], b"\xff\xd8\xff", b"GIF87a", b"RIFF0000WEBP"] {
            assert!(SNIFFABLE.contains(&sniff(bytes).unwrap()));
        }
    }
}
