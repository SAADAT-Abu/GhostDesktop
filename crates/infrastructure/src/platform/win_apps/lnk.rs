//! @author kongweiguang

use std::{fs, path::Path};

const LNK_HEADER_LEN: usize = 0x4C;

pub const MAX_LNK_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ParsedLnk {
    pub target_path: Option<String>,
    pub arguments: Option<String>,
    pub working_directory: Option<String>,
}

pub fn read_lnk(path: &Path) -> Option<ParsedLnk> {
    let is_lnk = path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"));
    if !is_lnk {
        return None;
    }
    let meta = fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_LNK_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    parse_lnk(&bytes)
}

pub fn read_lnk_target_path(path: &Path) -> Option<String> {
    read_lnk(path)?.target_path
}

pub fn parse_lnk_target_path(bytes: &[u8]) -> Option<String> {
    parse_lnk(bytes)?.target_path
}

pub fn parse_lnk(bytes: &[u8]) -> Option<ParsedLnk> {
    if bytes.len() < LNK_HEADER_LEN + 4 || read_u32(bytes, 0)? != LNK_HEADER_LEN as u32 {
        return None;
    }
    let flags = read_u32(bytes, 0x14)?;
    let has_id_list = flags & 0x1 != 0;
    let has_link_info = flags & 0x2 != 0;
    let is_unicode = flags & 0x80 != 0;
    let mut cursor = LNK_HEADER_LEN;
    if has_id_list {
        let id_list_size = usize::from(read_u16(bytes, cursor)?);
        cursor = cursor.checked_add(2)?.checked_add(id_list_size)?;
    }

    let mut parsed = ParsedLnk::default();
    if has_link_info {
        let info = bytes.get(cursor..)?;
        let info_size = read_u32(info, 0)? as usize;
        let info = info.get(..info_size)?;
        let header_size = read_u32(info, 4)? as usize;
        let info_flags = read_u32(info, 8)?;
        if info_flags & 0x1 != 0 {
            let local_base = read_u32(info, 16)? as usize;
            let suffix = read_u32(info, 24)? as usize;
            let (unicode_base, unicode_suffix) = if header_size >= 0x24 {
                (read_u32(info, 28)? as usize, read_u32(info, 32)? as usize)
            } else {
                (0, 0)
            };
            let base = (unicode_base != 0)
                .then(|| read_utf16_cstr(info, unicode_base))
                .flatten()
                .or_else(|| read_ansi_cstr(info, local_base));
            if let Some(base) = base {
                let tail = (unicode_suffix != 0)
                    .then(|| read_utf16_cstr(info, unicode_suffix))
                    .flatten()
                    .or_else(|| {
                        (suffix != 0)
                            .then(|| read_ansi_cstr(info, suffix))
                            .flatten()
                    })
                    .unwrap_or_default();
                let full = format!("{base}{tail}");
                let trimmed = full.trim();
                if !trimmed.is_empty() {
                    parsed.target_path = Some(trimmed.to_owned());
                }
            }
        }
        cursor = cursor.checked_add(info_size)?;
    }

    let string_order = [
        (0x04u32, false, false), // HasName
        (0x08u32, false, false), // HasRelativePath
        (0x10u32, true, false),  // HasWorkingDir
        (0x20u32, false, true),  // HasArguments
        (0x40u32, false, false), // HasIconLocation
    ];
    for (bit, is_working_dir, is_arguments) in string_order {
        if flags & bit == 0 {
            continue;
        }
        let value = if is_unicode {
            read_counted_utf16(bytes, &mut cursor)?
        } else {
            read_counted_ansi(bytes, &mut cursor)?
        };
        let trimmed = value.trim();
        if is_working_dir && !trimmed.is_empty() {
            parsed.working_directory = Some(trimmed.to_owned());
        }
        if is_arguments && !trimmed.is_empty() {
            parsed.arguments = Some(trimmed.to_owned());
        }
    }

    if parsed.target_path.is_none()
        && parsed.arguments.is_none()
        && parsed.working_directory.is_none()
    {
        None
    } else {
        Some(parsed)
    }
}

fn read_counted_utf16(bytes: &[u8], cursor: &mut usize) -> Option<String> {
    let count = usize::from(read_u16(bytes, *cursor)?);
    *cursor = cursor.checked_add(2)?;
    let byte_len = count.checked_mul(2)?;
    let raw = bytes.get(*cursor..cursor.checked_add(byte_len)?)?;
    *cursor = cursor.checked_add(byte_len)?;
    let units: Vec<u16> = raw
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .collect();
    Some(String::from_utf16_lossy(&units))
}

fn read_counted_ansi(bytes: &[u8], cursor: &mut usize) -> Option<String> {
    let count = usize::from(read_u16(bytes, *cursor)?);
    *cursor = cursor.checked_add(2)?;
    let raw = bytes.get(*cursor..cursor.checked_add(count)?)?;
    *cursor = cursor.checked_add(count)?;
    decode_ansi_bytes(raw)
}

fn decode_ansi_bytes(raw: &[u8]) -> Option<String> {
    if raw.is_empty() {
        return Some(String::new());
    }
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::{CP_ACP, MB_ERR_INVALID_CHARS, MultiByteToWideChar};
        let mut units = vec![0u16; raw.len()];
        let count =
            unsafe { MultiByteToWideChar(CP_ACP, MB_ERR_INVALID_CHARS, raw, Some(&mut units)) };
        if count <= 0 {
            return None;
        }
        String::from_utf16(&units[..count as usize]).ok()
    }
    #[cfg(not(windows))]
    {
        std::str::from_utf8(raw).ok().map(str::to_owned)
    }
}

fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    let raw = bytes.get(offset..offset.checked_add(2)?)?;
    Some(u16::from_le_bytes([raw[0], raw[1]]))
}

fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    let raw = bytes.get(offset..offset.checked_add(4)?)?;
    Some(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
}

fn read_ansi_cstr(bytes: &[u8], offset: usize) -> Option<String> {
    let tail = bytes.get(offset..)?;
    let end = tail.iter().position(|&b| b == 0)?;
    #[cfg(windows)]
    {
        if end == 0 {
            return Some(String::new());
        }
        decode_ansi_bytes(&tail[..end])
    }
    #[cfg(not(windows))]
    std::str::from_utf8(&tail[..end]).ok().map(str::to_owned)
}

fn read_utf16_cstr(bytes: &[u8], offset: usize) -> Option<String> {
    let tail = bytes.get(offset..)?;
    let units: Vec<u16> = tail
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&pair| u16::from_le_bytes(pair))
        .take_while(|unit| *unit != 0)
        .collect();
    (!units.is_empty()).then(|| String::from_utf16_lossy(&units))
}
