//! Text in the encoding `svn` uses for its arguments, `--targets` files and
//! messages: the system code page on Windows, UTF-8 elsewhere.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
};

/// `path` in a form `svn` can read, or `None` when there is none.
///
/// On Windows, `svn` refuses names outside the system code page (`日本.txt` on
/// a Western system). The short name Windows keeps for such a file (`B109~1.TXT`)
/// works, because `svn` turns it back into the real one.
///
/// Only the names that need it are replaced.
pub fn readable(path: &Path) -> Option<PathBuf> {
    readable_in(Path::new(""), path)
}

/// [`readable`] for a `path` from `folder`, which is where `svn` runs.
pub fn readable_in(folder: &Path, path: &Path) -> Option<PathBuf> {
    let fits = |name: &OsStr| name.to_str().is_some_and(|text| encode(text).is_some());
    if fits(path.as_os_str()) {
        return Some(path.to_path_buf());
    }
    let mut real = folder.to_path_buf();
    let mut found = PathBuf::new();
    for part in path.components() {
        real.push(part);
        if fits(part.as_os_str()) {
            found.push(part);
        } else {
            let short = short(&real)?;
            found.push(short.file_name().filter(|name| fits(name))?);
        }
    }
    Some(found)
}
/// `text` as `svn` reads it from a file, or `None` when it can't be written so.
pub fn encode(text: &str) -> Option<Vec<u8>> {
    if text.is_ascii() {
        return Some(text.as_bytes().to_vec());
    }
    system::encode(text)
}

/// Reads what `svn` wrote to a pipe.
pub fn decode(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => system::decode(bytes),
    }
}

#[cfg(not(windows))]
fn short(_: &Path) -> Option<PathBuf> {
    None
}

#[cfg(not(windows))]
mod system {
    pub fn encode(text: &str) -> Option<Vec<u8>> {
        Some(text.as_bytes().to_vec())
    }

    pub fn decode(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

#[cfg(windows)]
fn short(path: &Path) -> Option<PathBuf> {
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };
    use windows_sys::Win32::Storage::FileSystem::GetShortPathNameW;

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: `wide` ends with a NUL, and a zero length asks only for the size.
    let size = unsafe { GetShortPathNameW(wide.as_ptr(), std::ptr::null_mut(), 0) };
    let mut buffer = vec![0u16; size as usize];
    // SAFETY: `buffer` has the length that is passed.
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), buffer.as_mut_ptr(), size) };
    if length == 0 || length >= size {
        return None;
    }
    buffer.truncate(length as usize);
    Some(PathBuf::from(OsString::from_wide(&buffer)))
}

#[cfg(windows)]
mod system {
    use std::ptr::{null, null_mut};

    use windows_sys::Win32::Globalization::{
        CP_ACP, CP_UTF8, GetACP, MultiByteToWideChar, WC_NO_BEST_FIT_CHARS, WideCharToMultiByte,
    };

    pub fn encode(text: &str) -> Option<Vec<u8>> {
        // SAFETY: it takes nothing and only reads a setting.
        if unsafe { GetACP() } == CP_UTF8 {
            return Some(text.as_bytes().to_vec());
        }
        let wide: Vec<u16> = text.encode_utf16().collect();
        let length = i32::try_from(wide.len()).ok()?;
        let mut replaced = 0;
        let mut convert = |out: *mut u8, size: i32| {
            // SAFETY: `wide` has `length` units, and `out` has `size` bytes (or
            // is null with a size of 0, which asks for the size).
            unsafe {
                WideCharToMultiByte(
                    CP_ACP,
                    WC_NO_BEST_FIT_CHARS,
                    wide.as_ptr(),
                    length,
                    out,
                    size,
                    null(),
                    &mut replaced,
                )
            }
        };
        let size = convert(null_mut(), 0);
        let mut bytes = vec![0u8; usize::try_from(size).ok()?];
        let written = convert(bytes.as_mut_ptr(), size);
        (written > 0 && written == size && replaced == 0).then_some(bytes)
    }

    pub fn decode(bytes: &[u8]) -> String {
        let lossy = || String::from_utf8_lossy(bytes).into_owned();
        let Ok(length) = i32::try_from(bytes.len()) else {
            return lossy();
        };
        let convert = |out: *mut u16, size: i32| {
            // SAFETY: `bytes` has `length` bytes, and `out` has `size` units (or
            // is null with a size of 0, which asks for the size).
            unsafe { MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), length, out, size) }
        };
        let size = convert(null_mut(), 0);
        let mut wide = vec![0u16; usize::try_from(size).unwrap_or(0)];
        if size <= 0 || convert(wide.as_mut_ptr(), size) != size {
            return lossy();
        }
        String::from_utf16_lossy(&wide)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_paths_stay_as_they_are() {
        assert_eq!(
            readable(Path::new("src/icon@2x.png")),
            Some(PathBuf::from("src/icon@2x.png"))
        );
    }

    #[test]
    fn text_survives_or_is_refused() {
        for text in ["plain", "café", "日本 🚀"] {
            if let Some(bytes) = encode(text) {
                assert_eq!(decode(&bytes), text);
            }
        }
    }

    #[test]
    fn a_path_that_does_not_exist_is_never_guessed() {
        let path = Path::new("no such folder/日本.txt");
        if let Some(found) = readable(path) {
            assert_eq!(found, path);
        }
    }
}
