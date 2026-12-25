//! What isn't versioned, and moving it to the Recycle Bin.
//!
//! `svn cleanup --remove-unversioned` deletes for good, also a working copy inside this one.
//! Windows deletes for good as well when something can't go to the Recycle Bin, unless it
//! is stopped just before.

use std::{
    collections::HashMap,
    fs,
    io::{self, BufReader},
    path::Path,
};

use super::{Cancel, ChangeKind, SvnCli, SvnError, conflict, xml};

/// Something that isn't versioned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Loose {
    pub path: String,
    /// A rule hides it from the list of changes.
    pub ignored: bool,
    pub folder: bool,
    /// How many files are in the folder; 1 for a file.
    pub files: usize,
    pub size: u64,
    /// There is a working copy or a repository in the folder.
    pub nested: bool,
}

/// What was moved to the Recycle Bin.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recycled {
    pub moved: Vec<String>,
    /// What is still there, and why.
    pub left: Vec<(String, String)>,
}

/// The unversioned and the ignored items, sorted by path. A folder is one of them, with
/// everything in it.
pub(super) fn loose(svn: &SvnCli, root: &Path, cancel: &Cancel) -> Result<Vec<Loose>, SvnError> {
    let args = ["status", "--no-ignore", "--xml", "--non-interactive", "."];
    let (mut changes, states) = {
        let mut text = Vec::new();
        svn.run_in(Some(root), args, cancel, |out| {
            out.read_to_end(&mut text)
                .map_err(|e| SvnError::Io(e.to_string()))
        })?;
        (
            xml::status(BufReader::new(&*text), root)?.changes,
            xml::states(BufReader::new(&*text), root)?,
        )
    };
    // The files beside a conflict are needed until it is resolved.
    conflict::mark_beside(&mut changes);
    let beside: HashMap<&str, ()> = changes
        .iter()
        .filter(|change| change.kind == ChangeKind::BesideConflict)
        .map(|change| (change.path.as_str(), ()))
        .collect();
    let mut found = Vec::new();
    for (path, (state, _)) in &states {
        let ignored = state == "ignored";
        if !(ignored || state == "unversioned") || beside.contains_key(path.as_str()) {
            continue;
        }
        if cancel.is_cancelled() {
            return Err(SvnError::Cancelled);
        }
        if let Some(item) = look(root, path, ignored) {
            found.push(item);
        }
    }
    found.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(found)
}

/// Describes the item at `path` as it is on disk, if it is there.
fn look(root: &Path, path: &str, ignored: bool) -> Option<Loose> {
    let place = root.join(path);
    let about = fs::symlink_metadata(&place).ok()?;
    let mut item = Loose {
        path: path.to_owned(),
        ignored,
        folder: about.is_dir(),
        ..Loose::default()
    };
    if about.is_dir() {
        // What can't be read is not counted, and Windows will say that it can't move it.
        let _ = count(&place, &mut item);
    } else {
        item.files = 1;
        item.size = about.len();
    }
    Some(item)
}

fn count(folder: &Path, item: &mut Loose) -> io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let entry = entry?;
        let name = entry.file_name();
        item.nested |= name == ".svn" || name == ".git" || name == ".hg";
        // A link to a folder is not one: what it leads to stays.
        if entry.file_type()?.is_dir() {
            count(&entry.path(), item)?;
        } else {
            item.files += 1;
            item.size += entry.metadata().map_or(0, |about| about.len());
        }
    }
    Ok(())
}

/// Moves `items` to the Recycle Bin, except those that are no longer what was shown.
pub(super) fn recycle(svn: &SvnCli, root: &Path, items: &[Loose]) -> Result<Recycled, SvnError> {
    let now = loose(svn, root, &Cancel::default())?;
    let mut done = Recycled::default();
    let mut good = Vec::new();
    for item in items {
        let same = now
            .binary_search_by(|other| other.path.cmp(&item.path))
            .is_ok_and(|at| now[at] == *item);
        if same {
            good.push(item.clone());
        } else {
            let why = "It changed since the list was made.".to_owned();
            done.left.push((item.path.clone(), why));
        }
    }
    let root = root.to_path_buf();
    // Windows wants a thread of its own kind for this.
    let moved = std::thread::spawn(move || bin::recycle(&root, good))
        .join()
        .map_err(|_| SvnError::Io("moving to the Recycle Bin failed".to_owned()))?;
    for (path, result) in moved {
        match result {
            Ok(()) => done.moved.push(path),
            Err(why) => done.left.push((path, why)),
        }
    }
    done.left.sort();
    Ok(done)
}

#[cfg(not(windows))]
mod bin {
    use std::path::Path;

    use super::Loose;

    pub fn recycle(_: &Path, items: Vec<Loose>) -> Vec<(String, Result<(), String>)> {
        let why = || Err("Ultra SVN only knows the Recycle Bin of Windows.".to_owned());
        items.into_iter().map(|item| (item.path, why())).collect()
    }
}

#[cfg(windows)]
mod bin {
    use std::{
        cell::Cell,
        fs,
        path::{Path, PathBuf},
        rc::Rc,
    };

    use windows::{
        Win32::{
            Foundation::{E_ABORT, E_ACCESSDENIED},
            System::Com::{
                CLSCTX_ALL, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
                CoUninitialize,
            },
            UI::Shell::{
                COPYENGINE_E_ACCESS_DENIED_SRC, COPYENGINE_E_RECYCLE_BIN_NOT_FOUND,
                COPYENGINE_E_RECYCLE_FORCE_NUKE, COPYENGINE_E_RECYCLE_PATH_TOO_LONG,
                COPYENGINE_E_RECYCLE_SIZE_TOO_BIG, COPYENGINE_E_RECYCLE_UNKNOWN_ERROR,
                COPYENGINE_E_SHARING_VIOLATION_SRC, FOF_NO_CONNECTED_ELEMENTS, FOF_NOCONFIRMATION,
                FOF_NOERRORUI, FOF_SILENT, FOF_WANTNUKEWARNING, FOFX_EARLYFAILURE,
                FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
                IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName,
                TSF_DELETE_RECYCLE_IF_POSSIBLE,
            },
        },
        core::{HRESULT, HSTRING, PCWSTR, Ref, Result, implement},
    };

    use windows_sys::Win32::{
        Storage::FileSystem::{
            GetDriveTypeW, GetVolumeNameForVolumeMountPointW, GetVolumePathNameW,
        },
        System::{
            Registry::{
                HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RegGetValueW,
            },
            WindowsProgramming::DRIVE_FIXED,
        },
    };

    use super::Loose;

    const FOR_GOOD: &str = "It can't go to the Recycle Bin, so it would be deleted for good.";

    /// Watches one deletion, and stops it when it would be for good.
    #[implement(IFileOperationProgressSink)]
    struct Watch {
        for_good: Rc<Cell<bool>>,
        recycled: Rc<Cell<bool>>,
    }

    impl IFileOperationProgressSink_Impl for Watch_Impl {
        fn PreDeleteItem(&self, flags: u32, _: Ref<IShellItem>) -> Result<()> {
            if flags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 == 0 {
                self.for_good.set(true);
                return Err(E_ABORT.into());
            }
            Ok(())
        }

        fn PostDeleteItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            result: HRESULT,
            created: Ref<IShellItem>,
        ) -> Result<()> {
            // What is made is the item in the Recycle Bin.
            self.recycled.set(result.is_ok() && created.is_some());
            Ok(())
        }

        fn StartOperations(&self) -> Result<()> {
            Ok(())
        }
        fn FinishOperations(&self, _: HRESULT) -> Result<()> {
            Ok(())
        }
        fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostRenameItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> Result<()> {
            Ok(())
        }
        fn PostMoveItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
        ) -> Result<()> {
            Ok(())
        }
        fn PostCopyItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
            Ok(())
        }
        fn PostNewItem(
            &self,
            _: u32,
            _: Ref<IShellItem>,
            _: &PCWSTR,
            _: &PCWSTR,
            _: u32,
            _: HRESULT,
            _: Ref<IShellItem>,
        ) -> Result<()> {
            Ok(())
        }
        fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
            Ok(())
        }
        fn ResetTimer(&self) -> Result<()> {
            Ok(())
        }
        fn PauseTimer(&self) -> Result<()> {
            Ok(())
        }
        fn ResumeTimer(&self) -> Result<()> {
            Ok(())
        }
    }

    pub fn recycle(
        root: &Path,
        items: Vec<Loose>,
    ) -> Vec<(String, std::result::Result<(), String>)> {
        // SAFETY: this thread is only for this, and what is begun here ends here.
        let begun = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        let root = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let done = items
            .into_iter()
            .map(|item| {
                // The shell doesn't take `/`.
                let place: PathBuf = root.join(&item.path).components().collect();
                let result = room(&place, item.size).and_then(|()| one(&place));
                (item.path, result)
            })
            .collect();
        if begun.is_ok() {
            // SAFETY: it goes with the call above.
            unsafe { CoUninitialize() };
        }
        done
    }

    /// Whether the Recycle Bin takes something of `size` bytes from `place`. Windows
    /// deletes for good what is too large, and doesn't say so before.
    fn room(place: &Path, size: u64) -> std::result::Result<(), String> {
        const EXPLORER: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\";
        let policy = format!("{EXPLORER}Policies\\Explorer");
        let bins = format!("{EXPLORER}Explorer\\BitBucket");
        let is_set = |key, path: &str, name| number(key, path, name).is_some_and(|n| n != 0);
        let off = [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE]
            .iter()
            .any(|key| is_set(*key, &policy, "NoRecycleFiles"));
        let Some(volume) = volume(place) else {
            return Err("This drive has no Recycle Bin, so it would be deleted for good.".into());
        };
        let bin = format!("{bins}\\Volume\\{volume}");
        if off || is_set(HKEY_CURRENT_USER, &bin, "NukeOnDelete") {
            return Err("Your Recycle Bin is turned off, so it would be deleted for good.".into());
        }
        // In megabytes. A drive has none until its Recycle Bin is used, and then Windows
        // still asks.
        match number(HKEY_CURRENT_USER, &bin, "MaxCapacity") {
            Some(most) if size >= u64::from(most) << 20 => {
                Err("It is too large for the Recycle Bin, so it would be deleted for good.".into())
            }
            _ => Ok(()),
        }
    }

    /// The name of the drive in this computer that holds `place`, such as `{5f0d…}`.
    fn volume(place: &Path) -> Option<String> {
        let name = HSTRING::from(place.as_os_str());
        let (mut top, mut volume) = ([0; 1024], [0; 64]);
        // SAFETY: each name ends with a zero, and each buffer has the length that is given.
        unsafe {
            let is_found = GetVolumePathNameW(name.as_ptr(), top.as_mut_ptr(), 1024) != 0
                && GetDriveTypeW(top.as_ptr()) == DRIVE_FIXED
                && GetVolumeNameForVolumeMountPointW(top.as_ptr(), volume.as_mut_ptr(), 64) != 0;
            if !is_found {
                return None;
            }
        }
        let volume = String::from_utf16_lossy(&volume);
        let (from, to) = (volume.find('{')?, volume.find('}')?);
        Some(volume.get(from..=to)?.to_owned())
    }

    fn number(key: HKEY, path: &str, name: &str) -> Option<u32> {
        let (path, name) = (HSTRING::from(path), HSTRING::from(name));
        let (mut value, mut size) = (0u32, 4);
        // SAFETY: the names end with a zero, and `size` is the size of `value`.
        let result = unsafe {
            RegGetValueW(
                key,
                path.as_ptr(),
                name.as_ptr(),
                RRF_RT_REG_DWORD,
                std::ptr::null_mut(),
                (&raw mut value).cast(),
                &mut size,
            )
        };
        (result == 0).then_some(value)
    }

    fn one(place: &Path) -> std::result::Result<(), String> {
        let (for_good, recycled) = (Rc::new(Cell::new(false)), Rc::new(Cell::new(false)));
        let watch = Watch {
            for_good: for_good.clone(),
            recycled: recycled.clone(),
        };
        let result = delete(place, watch.into());
        // Whether a link leads anywhere doesn't matter.
        let is_gone = fs::symlink_metadata(place).is_err();
        if for_good.get() {
            return Err(FOR_GOOD.into());
        }
        match result {
            Ok(()) if recycled.get() && is_gone => Ok(()),
            Ok(()) if is_gone => Err("It is gone, but not in the Recycle Bin.".into()),
            Ok(()) => Err("Windows didn't move it. A program may have it open.".into()),
            Err(error) => Err(match error.code() {
                COPYENGINE_E_SHARING_VIOLATION_SRC => "A program has it open.".into(),
                COPYENGINE_E_ACCESS_DENIED_SRC | E_ACCESSDENIED => {
                    "Windows doesn't let you move it.".into()
                }
                COPYENGINE_E_RECYCLE_FORCE_NUKE
                | COPYENGINE_E_RECYCLE_SIZE_TOO_BIG
                | COPYENGINE_E_RECYCLE_PATH_TOO_LONG
                | COPYENGINE_E_RECYCLE_BIN_NOT_FOUND
                | COPYENGINE_E_RECYCLE_UNKNOWN_ERROR => FOR_GOOD.into(),
                code => {
                    let words = error.message();
                    let words = words.trim_end_matches(".").trim();
                    let words = if words.is_empty() {
                        "Windows couldn't move it"
                    } else {
                        words
                    };
                    format!("{words} ({:#010x}).", code.0)
                }
            }),
        }
    }

    fn delete(place: &Path, watch: IFileOperationProgressSink) -> Result<()> {
        // SAFETY: COM was begun on this thread. The name lives until the item is made, and
        // the operation holds what it was given until it is done.
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOperationFlags(
                FOFX_RECYCLEONDELETE
                    | FOFX_EARLYFAILURE
                    | FOF_NOCONFIRMATION
                    | FOF_NOERRORUI
                    | FOF_SILENT
                    // Should `room` be wrong, Windows asks before it deletes for good.
                    | FOF_WANTNUKEWARNING
                    // Not the folder of pictures beside a saved web page.
                    | FOF_NO_CONNECTED_ELEMENTS,
            )?;
            let name = HSTRING::from(place.as_os_str());
            let item: IShellItem = SHCreateItemFromParsingName(&name, None)?;
            operation.DeleteItem(&item, &watch)?;
            operation.PerformOperations()?;
            match operation.GetAnyOperationsAborted()?.as_bool() {
                true => Err(E_ABORT.into()),
                false => Ok(()),
            }
        }
    }
}
