//! The folder Ultra SVN opens with: the one on the command line, else the last one.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

const FILE: &str = "last-folder.txt";

static ARGUMENT: OnceLock<PathBuf> = OnceLock::new();

/// Opens `folder` at the start instead of the last one.
pub fn open_at_start(folder: PathBuf) {
    let _ = ARGUMENT.set(folder);
}

pub(crate) fn first_folder() -> Option<PathBuf> {
    if let Some(folder) = ARGUMENT.get() {
        return Some(folder.clone());
    }
    let last = fs::read_to_string(nsh_core::data_dir()?.join(FILE)).ok()?;
    Some(PathBuf::from(last)).filter(|folder| folder.is_dir())
}

pub(crate) fn remember(folder: &Path) {
    let (Some(data), Some(folder)) = (nsh_core::data_dir(), folder.to_str()) else {
        return;
    };
    let saved = fs::create_dir_all(&data).and_then(|()| fs::write(data.join(FILE), folder));
    if let Err(error) = saved {
        log::warn!("could not remember the folder: {error}");
    }
}
