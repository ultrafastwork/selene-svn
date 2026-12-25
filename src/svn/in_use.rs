//! Who has a working copy open.
//!
//! `svn cleanup` takes away any lock it finds, also that of a program that is still at
//! work, and Subversion itself warns that this can break the working copy. Every program
//! that works on one keeps its database open meanwhile, which Windows can tell.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Use {
    Nobody,
    /// Subversion programs are at work, by name.
    Subversion(Vec<String>),
    /// Something has it open, or there is no way to know. This says what.
    Unsure(String),
}

/// Programs that change working copies, without `.exe`.
const CLIENTS: [&str; 9] = [
    "svn",
    "svnversion",
    "svnsync",
    "tortoiseproc",
    "tortoisemerge",
    "ultra-svn",
    "rapidsvn",
    "smartsvn",
    "syncro",
];

/// Whether this is a Subversion client, from the name of its program.
fn is_client(program: &str) -> bool {
    let name = program.to_lowercase();
    CLIENTS.contains(&name.trim_end_matches(".exe"))
}

/// Looks who has `database` open. The processes in `own` don't count: this app only reads
/// while it asks.
#[cfg(windows)]
pub fn of(database: &Path, own: &dyn Fn(u32) -> bool) -> Use {
    use std::{
        path::{Component, Prefix},
        thread,
        time::Duration,
    };

    // The real place: a drive letter can stand for a folder of another computer.
    let real = std::fs::canonicalize(database);
    let first = real.as_ref().ok().and_then(|p| p.components().next());
    if let Some(Component::Prefix(prefix)) = first
        && matches!(prefix.kind(), Prefix::VerbatimUNC(..) | Prefix::UNC(..))
    {
        return Use::Unsure(
            "It is on a network drive, so a program on another computer may be using it."
                .to_owned(),
        );
    }
    // A program that runs `svn` several times lets go of it in between, and others only
    // look at it for a moment.
    let (mut free, mut last) = (0, Vec::new());
    for _ in 0..10 {
        match windows::is_free(database) {
            Ok(true) => free += 1,
            Ok(false) => {
                last = windows::users(database);
                let others = last.iter().any(|(id, _)| !own(*id));
                if !last.is_empty() && !others {
                    free += 1;
                } else {
                    free = 0;
                }
            }
            Err(error) => return Use::Unsure(format!("It can't be opened: {error}")),
        }
        if free == 3 {
            return Use::Nobody;
        }
        thread::sleep(Duration::from_millis(70));
    }
    let mut names: Vec<String> = last
        .into_iter()
        .filter(|(id, _)| !own(*id))
        .map(|(_, name)| name)
        .collect();
    names.sort();
    names.dedup();
    if names.iter().any(|name| is_client(name)) {
        names.retain(|name| is_client(name));
        return Use::Subversion(names);
    }
    Use::Unsure(match names.is_empty() {
        true => "Another program has it open, and Windows doesn't say which.".to_owned(),
        false => format!(
            "{} has it open. Ultra SVN can't tell what it is doing.",
            names.join(", ")
        ),
    })
}

#[cfg(not(windows))]
pub fn of(_: &Path, _: &dyn Fn(u32) -> bool) -> Use {
    Use::Unsure("Ultra SVN can't tell here whether another program is using it.".to_owned())
}

#[cfg(windows)]
mod windows {
    use std::{
        ffi::{CStr, OsString},
        fs::OpenOptions,
        io,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
        },
        path::{Path, PathBuf},
    };

    use windows_sys::{
        Win32::{
            Foundation::{CloseHandle, ERROR_SHARING_VIOLATION, FreeLibrary, HMODULE},
            System::{
                LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
                RestartManager::{CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RM_UNIQUE_PROCESS},
                Threading::{
                    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
                },
            },
        },
        core::{PCWSTR, PWSTR},
    };

    /// Whether nobody has `file` open.
    pub fn is_free(file: &Path) -> io::Result<bool> {
        match OpenOptions::new().read(true).share_mode(0).open(file) {
            Ok(_) => Ok(true),
            Err(error) if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// A library of Windows that is only there while it is needed.
    pub struct Library(HMODULE);

    impl Library {
        pub fn load(name: &str) -> Option<Library> {
            let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
            // SAFETY: the name ends with a NUL, and only Windows' own folder is searched.
            let module = unsafe {
                LoadLibraryExW(
                    wide.as_ptr(),
                    std::ptr::null_mut(),
                    LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            };
            (!module.is_null()).then_some(Library(module))
        }

        /// The function called `name`.
        ///
        /// # Safety
        ///
        /// `F` has to be the type of that function, and not be used after the library.
        pub unsafe fn get<F: Copy>(&self, name: &CStr) -> Option<F> {
            const { assert!(size_of::<F>() == size_of::<usize>()) };
            // SAFETY: the module is loaded, and the name ends with a NUL.
            let found = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) }?;
            // SAFETY: both are pointers to a function, and the caller knows its type.
            Some(unsafe { std::mem::transmute_copy(&found) })
        }
    }

    impl Drop for Library {
        fn drop(&mut self) {
            // SAFETY: it was loaded here, and nothing of it is used any more.
            unsafe { FreeLibrary(self.0) };
        }
    }

    type Start = unsafe extern "system" fn(*mut u32, u32, PWSTR) -> u32;
    type Register = unsafe extern "system" fn(
        u32,
        u32,
        *const PCWSTR,
        u32,
        *const RM_UNIQUE_PROCESS,
        u32,
        *const PCWSTR,
    ) -> u32;
    type List =
        unsafe extern "system" fn(u32, *mut u32, *mut u32, *mut RM_PROCESS_INFO, *mut u32) -> u32;
    type End = unsafe extern "system" fn(u32) -> u32;

    /// The processes that have `file` open, with their names. Empty when Windows won't say.
    pub fn users(file: &Path) -> Vec<(u32, String)> {
        find(file).unwrap_or_default()
    }

    fn find(file: &Path) -> Option<Vec<(u32, String)>> {
        let manager = Library::load("rstrtmgr.dll")?;
        // SAFETY: these are the types that Windows documents for them.
        let (start, register, list, end) = unsafe {
            (
                manager.get::<Start>(c"RmStartSession")?,
                manager.get::<Register>(c"RmRegisterResources")?,
                manager.get::<List>(c"RmGetList")?,
                manager.get::<End>(c"RmEndSession")?,
            )
        };
        let mut session = 0;
        let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
        // SAFETY: the key has the length it needs.
        if unsafe { start(&mut session, 0, key.as_mut_ptr()) } != 0 {
            return None;
        }
        let wide: Vec<u16> = file.as_os_str().encode_wide().chain([0]).collect();
        let files = [wide.as_ptr()];
        let mut found = vec![RM_PROCESS_INFO::default(); 16];
        let (mut needed, mut count, mut reasons) = (0, found.len() as u32, 0);
        // SAFETY: one file name is passed, and `found` has room for `count`.
        let done = unsafe {
            register(
                session,
                1,
                files.as_ptr(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
            ) == 0
                && list(
                    session,
                    &mut needed,
                    &mut count,
                    found.as_mut_ptr(),
                    &mut reasons,
                ) == 0
        };
        // SAFETY: the session was started above.
        unsafe { end(session) };
        if !done {
            return None;
        }
        found.truncate(count as usize);
        let named = found.iter().map(|process| {
            let id = process.Process.dwProcessId;
            let shown = || {
                let name = process.strAppName.iter().copied().take_while(|c| *c != 0);
                String::from_utf16_lossy(&name.collect::<Vec<_>>())
            };
            (id, program(id).unwrap_or_else(shown))
        });
        Some(named.collect())
    }

    /// The file name of the program that the process `id` runs.
    fn program(id: u32) -> Option<String> {
        // SAFETY: it takes no pointers.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id) };
        if process.is_null() {
            return None;
        }
        let mut name = vec![0u16; 1024];
        let mut length = name.len() as u32;
        // SAFETY: the handle is open, and `name` has the length that is passed.
        let done =
            unsafe { QueryFullProcessImageNameW(process, 0, name.as_mut_ptr(), &mut length) };
        // SAFETY: it was opened above.
        unsafe { CloseHandle(process) };
        let path = PathBuf::from(OsString::from_wide(&name[..length as usize]));
        let file = path.file_name()?.to_string_lossy().into_owned();
        (done != 0).then_some(file)
    }
}

#[cfg(windows)]
pub use windows::Library;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clients_are_known_by_name() {
        assert!(is_client("svn.exe") && is_client("TortoiseProc.exe"));
        assert!(!is_client("TSVNCache.exe") && !is_client("svnserve.exe"));
    }

    #[test]
    #[cfg(windows)]
    fn an_open_file_has_a_user() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("wc.db");
        std::fs::write(&file, "x").unwrap();
        assert_eq!(of(&file, &|_| false), Use::Nobody);
        let held = std::fs::File::open(&file).unwrap();
        assert!(matches!(of(&file, &|_| false), Use::Unsure(why) if why.contains("has it open")));
        // What this app reads itself is no reason to wait.
        assert_eq!(of(&file, &|id| id == std::process::id()), Use::Nobody);
        drop(held);
        assert_eq!(of(&file, &|_| false), Use::Nobody);
    }
}
