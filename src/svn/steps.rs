//! What an interrupted operation still has to do.
//!
//! Subversion writes its last steps in a list in the working copy's database, and the next
//! cleanup does them. Some put a file in place or remove one, whatever became of it since.
//! No command of `svn` shows the list, so it is read with the SQLite of Windows.

use std::path::Path;

/// The steps that put a file somewhere or remove one.
const WRITES: [&[u8]; 5] = [
    b"file-install",
    b"file-remove",
    b"file-move",
    b"file-copy-translated",
    b"dir-remove",
];

/// The words of a step, such as `(file-remove 5 a.txt)`: each is a bare word, or has its
/// length in front.
fn words(mut step: &[u8]) -> Option<Vec<&[u8]>> {
    let mut found = Vec::new();
    while let Some((first, rest)) = step.split_first() {
        match first {
            b'(' | b')' | b' ' | b'\n' | b'\r' | b'\t' => step = rest,
            b'0'..=b'9' => {
                let digits = step.iter().take_while(|b| b.is_ascii_digit()).count();
                let length: usize = std::str::from_utf8(&step[..digits]).ok()?.parse().ok()?;
                // One space comes before the word.
                let word = step.get(digits + 1..)?;
                found.push(word.get(..length)?);
                step = &word[length..];
            }
            _ => {
                let end = step
                    .iter()
                    .position(|b| matches!(b, b'(' | b')' | b' ' | b'\n' | b'\r' | b'\t'));
                let (word, rest) = step.split_at(end.unwrap_or(step.len()));
                found.push(word);
                step = rest;
            }
        }
    }
    Some(found)
}

/// What may be a path in `step`, if it is one that writes.
fn paths(step: &[u8]) -> Option<Vec<String>> {
    let words = words(step)?;
    let (kind, rest) = words.split_first()?;
    if !WRITES.contains(kind) {
        return Some(Vec::new());
    }
    rest.iter()
        .map(|word| String::from_utf8(word.to_vec()).ok())
        .collect()
}

/// The paths that the next cleanup may write to or remove, from the top of the working
/// copy. Among them can be words that are none.
pub fn threatened(database: &Path) -> Result<Vec<String>, String> {
    let mut found = Vec::new();
    let mut unknown = false;
    read(database, &mut |step| match paths(step) {
        Some(paths) => found.extend(paths),
        None => unknown = true,
    })?;
    if unknown {
        return Err("A step can't be read.".to_owned());
    }
    found.sort();
    found.dedup();
    Ok(found)
}

#[cfg(not(windows))]
fn read(_: &Path, _: &mut dyn FnMut(&[u8])) -> Result<(), String> {
    Err("There is no SQLite to read them with.".to_owned())
}

#[cfg(windows)]
fn read(database: &Path, found: &mut dyn FnMut(&[u8])) -> Result<(), String> {
    use std::{
        ffi::{CString, c_char, c_int, c_void},
        ptr::{null, null_mut},
    };

    use super::in_use::Library;

    type Open =
        unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
    type Prepare = unsafe extern "system" fn(
        *mut c_void,
        *const c_char,
        c_int,
        *mut *mut c_void,
        *mut *const c_char,
    ) -> c_int;
    type One = unsafe extern "system" fn(*mut c_void) -> c_int;
    type Blob = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
    type Bytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
    const READ_ONLY: c_int = 1;
    const ROW: c_int = 100;
    const DONE: c_int = 101;

    let library = Library::load("winsqlite3.dll").ok_or("Windows has no SQLite.")?;
    let missing = "Windows' SQLite is not the one that is known.";
    // SAFETY: these are the types in SQLite's own header.
    let (open, prepare, step, blob, bytes, finalize, close) = unsafe {
        (
            library.get::<Open>(c"sqlite3_open_v2").ok_or(missing)?,
            library
                .get::<Prepare>(c"sqlite3_prepare_v2")
                .ok_or(missing)?,
            library.get::<One>(c"sqlite3_step").ok_or(missing)?,
            library.get::<Blob>(c"sqlite3_column_blob").ok_or(missing)?,
            library
                .get::<Bytes>(c"sqlite3_column_bytes")
                .ok_or(missing)?,
            library.get::<One>(c"sqlite3_finalize").ok_or(missing)?,
            library.get::<One>(c"sqlite3_close_v2").ok_or(missing)?,
        )
    };
    let name = database.to_str().ok_or("Its folder has a strange name.")?;
    let name = CString::new(name).map_err(|e| e.to_string())?;
    let (mut connection, mut query) = (null_mut(), null_mut());
    // SAFETY: the texts end with a NUL. A blob is only read before the next step, with the
    // length that SQLite gives for it. Whatever happens, both are closed once: SQLite
    // allows that for one that wasn't opened.
    let last = unsafe {
        let mut last = open(name.as_ptr(), &mut connection, READ_ONLY, null());
        if last == 0 {
            let sql = c"SELECT work FROM work_queue ORDER BY id";
            last = prepare(connection, sql.as_ptr(), -1, &mut query, null_mut());
        }
        while last == 0 || last == ROW {
            last = step(query);
            if last == ROW {
                let (start, length) = (blob(query, 0), bytes(query, 0));
                if !start.is_null() && length > 0 {
                    found(std::slice::from_raw_parts(start.cast(), length as usize));
                }
            }
        }
        finalize(query);
        close(connection);
        last
    };
    match last {
        DONE => Ok(()),
        code => Err(format!("SQLite's error {code}.")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_are_taken_apart() {
        assert_eq!(
            paths(b"(file-remove 8 a b).txt)"),
            Some(vec!["a b).txt".into()])
        );
        assert_eq!(
            paths(b"(file-install 5 d.txt 1 1 1 0)"),
            Some(vec!["d.txt".into(), "1".into(), "0".into()])
        );
        assert_eq!(
            paths("(file-move 1 a 6 日本)".as_bytes()),
            Some(vec!["a".into(), "日本".into()])
        );
        // It only looks at the file.
        assert_eq!(paths(b"(sync-file-flags 5 d.txt)"), Some(Vec::new()));
        assert_eq!(paths(b"(file-remove 80 d.txt)"), None);
        assert_eq!(paths(b""), None);
    }
}
