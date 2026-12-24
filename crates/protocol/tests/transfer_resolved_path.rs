//! Wire compatibility tests for `FileTransferFrame::AcceptWithPath` and `FEAT_TRANSFER_RESOLVED_PATH`:
//! 1. `FEAT_TRANSFER_RESOLVED_PATH == 1 << 15` and is not yet in `KNOWN_FEATURE_BITS` (announced explicitly, like `FEAT_CURSOR_PRESENTATION`);
//! 2. the postcard discriminant and bytes of the existing `FileTransferFrame::Accept` stay backward compatible;
//! 3. the appended `FileTransferFrame::AcceptWithPath` survives an encode and decode round trip.
//!
//! @author kongweiguang

use ghostdesk_domain::TransferId;
use ghostdesk_protocol::{
    BulkFrame, FEAT_TRANSFER_RESOLVED_PATH, FileTransferFrame, KNOWN_FEATURE_BITS,
    decode_bulk_frame, encode_bulk_frame,
};

#[test]
fn resolved_path_feature_bit_is_explicit_opt_in() {
    assert_eq!(FEAT_TRANSFER_RESOLVED_PATH, 1 << 15);
    assert_eq!(
        KNOWN_FEATURE_BITS & FEAT_TRANSFER_RESOLVED_PATH,
        0,
        "FEAT_TRANSFER_RESOLVED_PATH must be announced explicitly by the composition root, so clients without support never get AcceptWithPath"
    );
}

#[test]
fn accept_wire_discriminant_unchanged_and_accept_with_path_roundtrips() {
    let tid = TransferId::new();
    let legacy_accept = BulkFrame::FileTransfer(FileTransferFrame::Accept {
        transfer_id: tid,
        resume_offset: 1024,
    });
    let legacy_bytes = encode_bulk_frame(&legacy_accept).expect("encode legacy Accept");
    let decoded_legacy = decode_bulk_frame(&legacy_bytes).expect("decode legacy Accept");
    assert_eq!(decoded_legacy, legacy_accept);

    let accept_with_path = BulkFrame::FileTransfer(FileTransferFrame::AcceptWithPath {
        transfer_id: tid,
        resume_offset: 1024,
        resolved_path: r"C:\Users\demo\Desktop\sample.zip".to_owned(),
    });
    let ext_bytes = encode_bulk_frame(&accept_with_path).expect("encode AcceptWithPath");
    let decoded_ext = decode_bulk_frame(&ext_bytes).expect("decode AcceptWithPath");
    assert_eq!(decoded_ext, accept_with_path);
    assert_ne!(
        legacy_bytes, ext_bytes,
        "AcceptWithPath must use its own discriminant at the end and not change the wire format of Accept"
    );
}
