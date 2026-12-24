//! Checks the hand-written PipeWire messages against the numbers in PipeWire's own headers.
//!
//! The expected numbers are written out here on purpose. Using the constants of the capture code
//! would only compare them with themselves, which is how a wrong one went unnoticed.
//!
//! @author kongweiguang

use super::{build_enum_video_format_pod, build_param_buffers_pod};

/// One property: its key, the type of its value, and the value's body as 32-bit words.
struct Prop {
    key: u32,
    value_type: u32,
    body: Vec<u32>,
}

/// Reads an SPA object: `size, type, object type, object id`, then the properties.
fn read_object(pod: &[u64]) -> (u32, u32, Vec<Prop>) {
    let words: Vec<u32> = pod
        .iter()
        .flat_map(|word| {
            let bytes = word.to_ne_bytes();
            [
                u32::from_ne_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
                u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
            ]
        })
        .collect();
    assert_eq!(words[1], 15, "SPA_TYPE_Object");
    let end = 2 + words[0] as usize / 4;
    let mut props = Vec::new();
    let mut at = 4;
    while at < end {
        let body_words = (words[at + 2] as usize).div_ceil(4);
        let body = words[at + 4..at + 4 + body_words].to_vec();
        props.push(Prop {
            key: words[at],
            value_type: words[at + 3],
            body,
        });
        // Every value is padded to 8 bytes.
        at += 4 + body_words.next_multiple_of(2);
    }
    (words[2], words[3], props)
}

fn prop(props: &[Prop], key: u32) -> &Prop {
    props
        .iter()
        .find(|prop| prop.key == key)
        .unwrap_or_else(|| panic!("property {key:#x} is missing"))
}

/// Sent as `Step` (2), these ranges made KDE refuse the capture with "no more input formats".
#[test]
fn size_and_max_framerate_are_offered_as_ranges() {
    let (object_type, id, props) = read_object(&build_enum_video_format_pod(1920, 1080, 60));
    assert_eq!((object_type, id), (0x40003, 3), "Format, EnumFormat");

    // Choice body: kind, flags, child size, child type, then default, minimum and maximum.
    let size = prop(&props, 0x20003);
    assert_eq!(size.value_type, 19, "SPA_TYPE_Choice");
    assert_eq!(
        size.body,
        [1, 0, 8, 10, 1920, 1080, 1, 1, 8192, 4320],
        "SPA_CHOICE_Range of rectangles"
    );
    let max_framerate = prop(&props, 0x20005);
    assert_eq!(max_framerate.value_type, 19, "SPA_TYPE_Choice");
    assert_eq!(
        max_framerate.body,
        [1, 0, 8, 11, 60, 1, 0, 1, 240, 1],
        "SPA_CHOICE_Range of fractions"
    );

    let format = prop(&props, 0x20001);
    assert_eq!(format.value_type, 19, "SPA_TYPE_Choice");
    assert_eq!(
        format.body,
        [3, 0, 4, 3, 12, 12, 8, 11, 7],
        "SPA_CHOICE_Enum of BGRA, BGRx, RGBA and RGBx"
    );
}

/// Key 5 is the alignment, so the accepted memory types never reached the other side.
#[test]
fn accepted_memory_types_use_the_data_type_key() {
    let mask = (1 << 1) | (1 << 2);
    let (object_type, id, props) = read_object(&build_param_buffers_pod(mask));
    assert_eq!((object_type, id), (0x40004, 5), "ParamBuffers, Buffers");
    assert_eq!(props.len(), 1);
    let data_type = prop(&props, 6);
    assert_eq!(data_type.value_type, 4, "SPA_TYPE_Int");
    assert_eq!(data_type.body, [mask]);
}
