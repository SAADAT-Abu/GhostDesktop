//! When reusing the main connection, the generation is carried before a new GoP, and late old
//! streams keep their original numbering. @author kongweiguang

use ghostdesk_protocol::VIDEO_FRAME_HEADER_SIZE;

const MAGIC: &[u8; 15] = b"GhostDeskEpoch1";
pub(crate) const STREAM_MASK: u64 = 0x0000_ffff_ffff_ffff;

/// A sentinel in an illegal codec position makes the preamble block mutually exclusive with valid
/// business frame headers.
pub(crate) fn prefix(epoch: u64) -> [u8; VIDEO_FRAME_HEADER_SIZE] {
    let mut bytes = [0xff; VIDEO_FRAME_HEADER_SIZE];
    bytes[..MAGIC.len()].copy_from_slice(MAGIC);
    bytes[MAGIC.len()..MAGIC.len() + 2].copy_from_slice(&(epoch as u16).to_be_bytes());
    bytes
}

/// Only aligned complete preamble blocks are accepted, so a half frame cannot be mistaken for a
/// path switch.
pub(crate) fn decode(bytes: &[u8; VIDEO_FRAME_HEADER_SIZE]) -> Option<u64> {
    let epoch = u16::from_be_bytes([bytes[MAGIC.len()], bytes[MAGIC.len() + 1]]) as u64;
    (epoch > 0 && *bytes == prefix(epoch)).then_some(epoch)
}
