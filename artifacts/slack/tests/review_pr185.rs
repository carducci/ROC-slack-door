//! Review 2 of PR 185 (ledger item 500, `door-files-video`): an MP4 is known by its `ftyp` box.
//!
//! `sniff_post` now checks for `ftyp` at byte 4 before it asks `sniff` for the image types. A
//! JPEG's signature is only its first three bytes, `FF D8 FF`; byte 3 is a marker and bytes 4..6
//! that segment's length, and an APPn segment's payload is anything (decoders skip it). So a
//! JPEG whose first segment is an APP1 of length 0x6674 (`ft`) with a payload beginning `ypisom`
//! is a well-formed JPEG that `sniff` (intake) calls `image/jpeg`, and the outgoing sniffer now
//! calls `video/mp4`. Before the change `sniff_post` answered `image/jpeg` for it.
//!
//! The same bytes then have two types: a JPEG a channel kept from a person, indexed as
//! `image/jpeg`, is posted by `b3=` to Slack named `<hex>.mp4`; and a host that leaves video out
//! (spec `configuration`, "A host that leaves video out") refuses this JPEG as
//! `file-type-refused` though it lists `image/jpeg`.

use roc_slack_door::{check_post, sniff, sniff_post, Accepts};

/// SOI, then an APP1 segment of length 0x6674 whose payload begins `ypisom`, then EOI.
fn jpeg_with_ftyp_at_byte_four() -> Vec<u8> {
    let mut jpeg = b"\xff\xd8\xff\xe1ftypisom".to_vec();
    jpeg.resize(4 + 0x6674, 0);
    jpeg.extend_from_slice(b"\xff\xd9");
    jpeg
}

#[test]
fn a_jpeg_whose_first_segment_spells_ftyp_is_still_a_jpeg_going_out() {
    let jpeg = jpeg_with_ftyp_at_byte_four();
    assert_eq!(sniff(&jpeg), Some("image/jpeg"), "intake calls it a JPEG");
    assert_eq!(sniff_post(&jpeg), Some("image/jpeg"), "the outgoing sniffer must agree with intake");
    let no_video = Accepts {
        types: vec!["image/png".to_owned(), "image/jpeg".to_owned(), "application/pdf".to_owned()],
        max_bytes: 10_485_760,
    };
    assert_eq!(check_post(&jpeg, &no_video), Ok("image/jpeg"), "a host that leaves video out still posts a JPEG");
}
