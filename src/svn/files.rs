//! Reading and replacing files without losing anybody's work.

use std::{
    fs::{self, File, OpenOptions},
    hash::{DefaultHasher, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

/// How long the versions from before are kept.
const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// The size and hash of a file, or `None` when it isn't there.
pub type Sum = Option<(u64, u64)>;

pub fn sum(path: &Path) -> io::Result<Sum> {
    if !path.is_file() {
        return Ok(None);
    }
    let mut file = File::open(path)?;
    let mut hasher = DefaultHasher::new();
    let mut buffer = vec![0; 64 * 1024];
    let mut size = 0;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            return Ok(Some((size, hasher.finish())));
        }
        hasher.write(&buffer[..read]);
        size += read as u64;
    }
}

/// What to put in the place of a file.
pub enum New {
    AsItIs,
    Bytes(Vec<u8>),
    Copy(PathBuf),
}

/// Fails when another program has `path` open. Some only look at it for a moment.
pub fn free(path: &Path) -> io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    std::os::windows::fs::OpenOptionsExt::share_mode(&mut options, 0);
    let mut tries = 0;
    loop {
        match options.open(path) {
            Ok(_) => return Ok(()),
            Err(error) if tries == 5 => {
                return Err(io::Error::new(
                    error.kind(),
                    format!("{}: {error}", path.display()),
                ));
            }
            Err(_) => tries += 1,
        }
        thread::sleep(Duration::from_millis(40));
    }
}

/// Makes a new folder for `name` in `kept`, and removes the old ones there.
pub fn new_kept(kept: &Path, name: &str) -> io::Result<PathBuf> {
    forget_old(kept);
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    fs::create_dir_all(kept)?;
    (0..)
        .map(|more| kept.join(format!("{name} {}", seconds + more)))
        .find_map(|folder| match fs::create_dir(&folder) {
            Ok(()) => Some(Ok(folder)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        })
        .ok_or(io::ErrorKind::AlreadyExists)?
}

/// Copies `file` to `copy`. Not `fs::copy`, which copies a read-only mark too.
pub fn copy(file: &Path, copy: &Path) -> io::Result<()> {
    if let Some(folder) = copy.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut copy = File::create(copy)?;
    io::copy(&mut File::open(file)?, &mut copy)?;
    copy.sync_all()
}

fn forget_old(kept: &Path) {
    let old = |entry: &fs::DirEntry| {
        let modified = entry.metadata().and_then(|m| m.modified()).ok()?;
        Some(modified.elapsed().ok()? > KEPT_FOR)
    };
    for entry in fs::read_dir(kept).into_iter().flatten().flatten() {
        if old(&entry) == Some(true)
            && let Err(error) = fs::remove_dir_all(entry.path())
        {
            log::warn!("could not remove {}: {error}", entry.path().display());
        }
    }
}

/// Puts `new` in the place of `file` in one step, so it is never half written.
pub fn put(file: &Path, new: &New) -> io::Result<()> {
    let folder = file.parent().ok_or(io::ErrorKind::NotFound)?;
    let mut temporary = match new {
        New::AsItIs => return Ok(()),
        _ => tempfile::NamedTempFile::new_in(folder)?,
    };
    match new {
        New::AsItIs => {}
        New::Bytes(bytes) => temporary.write_all(bytes)?,
        New::Copy(from) => {
            io::copy(&mut File::open(from)?, &mut temporary)?;
        }
    }
    temporary.as_file().sync_all()?;
    replace(file, temporary.into_temp_path())
}

#[cfg(windows)]
fn replace(file: &Path, new: tempfile::TempPath) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{REPLACEFILE_IGNORE_MERGE_ERRORS, ReplaceFileW};

    if !file.exists() {
        return new.persist(file).map_err(|e| e.error);
    }
    let mut permissions = fs::metadata(file)?.permissions();
    if permissions.readonly() {
        // `svn resolve` does this as well.
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(file, permissions)?;
    }
    let wide = |path: &Path| -> Vec<u16> { path.as_os_str().encode_wide().chain([0]).collect() };
    let (to, from) = (wide(file), wide(&new));
    // SAFETY: both names end with a NUL, and the null pointers mean no backup and
    // nothing reserved.
    let done = unsafe {
        ReplaceFileW(
            to.as_ptr(),
            from.as_ptr(),
            std::ptr::null(),
            REPLACEFILE_IGNORE_MERGE_ERRORS,
            std::ptr::null(),
            std::ptr::null(),
        )
    };
    if done == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn replace(file: &Path, new: tempfile::TempPath) -> io::Result<()> {
    new.persist(file).map_err(|e| e.error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copies_are_forgotten_after_a_month() {
        let temp = tempfile::tempdir().unwrap();
        let (kept, file) = (temp.path().join("kept"), temp.path().join("a.txt"));
        fs::write(&file, "text").unwrap();
        let first = new_kept(&kept, "a.txt").unwrap();
        let second = new_kept(&kept, "a.txt").unwrap();
        assert_ne!(first, second);
        copy(&file, &second.join("a.txt")).unwrap();
        assert_eq!(fs::read_to_string(second.join("a.txt")).unwrap(), "text");

        let old = kept.join("old.txt 1");
        fs::create_dir(&old).unwrap();
        fs::write(old.join("old.txt"), "old").unwrap();
        age(&old);
        forget_old(&kept);
        assert!(!old.exists() && first.exists() && second.exists());
    }

    #[cfg(windows)]
    fn age(folder: &Path) {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let folder = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(folder)
            .unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        folder.set_modified(SystemTime::now() - 31 * day).unwrap();
    }

    #[cfg(not(windows))]
    fn age(folder: &Path) {
        let day = Duration::from_secs(24 * 60 * 60);
        let folder = File::open(folder).unwrap();
        folder.set_modified(SystemTime::now() - 31 * day).unwrap();
    }
}
