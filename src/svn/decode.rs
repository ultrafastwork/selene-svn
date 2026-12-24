//! Turning file bytes into text that can be compared.

/// How much of a file is searched for NUL bytes, as git does.
const SNIFF: usize = 8000;

/// The text of `bytes`, or `None` when they are binary. Bytes that are not
/// valid UTF-8 show as replacement characters.
pub fn text(bytes: Vec<u8>) -> Option<String> {
    match bytes.as_slice() {
        [0xEF, 0xBB, 0xBF, rest @ ..] => return Some(String::from_utf8_lossy(rest).into_owned()),
        [0xFF, 0xFE, rest @ ..] => return Some(utf16(rest, u16::from_le_bytes)),
        [0xFE, 0xFF, rest @ ..] => return Some(utf16(rest, u16::from_be_bytes)),
        _ => {}
    }
    if bytes[..bytes.len().min(SNIFF)].contains(&0) {
        return None;
    }
    Some(match String::from_utf8(bytes) {
        Ok(text) => text,
        Err(error) => String::from_utf8_lossy(error.as_bytes()).into_owned(),
    })
}

fn utf16(bytes: &[u8], unit: fn([u8; 2]) -> u16) -> String {
    let units = bytes.as_chunks().0.iter().map(|pair| unit(*pair));
    char::decode_utf16(units)
        .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_common_encodings() {
        assert_eq!(text(b"plain".to_vec()).as_deref(), Some("plain"));
        assert_eq!(text(b"\xEF\xBB\xBFbom".to_vec()).as_deref(), Some("bom"));
        assert_eq!(text(b"\xFF\xFEh\0i\0".to_vec()).as_deref(), Some("hi"));
        assert_eq!(text(b"\xFE\xFF\0h\0i".to_vec()).as_deref(), Some("hi"));
        assert_eq!(text(b"caf\xE9".to_vec()).as_deref(), Some("caf\u{FFFD}"));
        assert_eq!(text(Vec::new()).as_deref(), Some(""));
    }

    #[test]
    fn nul_bytes_are_binary() {
        assert_eq!(text(b"\x89PNG\0\0".to_vec()), None);
    }
}
