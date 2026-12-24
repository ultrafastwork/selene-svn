//! Noticing that a working copy changed.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The state of a working copy's database. Every commit, update or other change to
/// what Subversion knows, in Selene or in any other client, writes to it. An edit of
/// a file does not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stamp {
    database: PathBuf,
    modified: SystemTime,
    size: u64,
    /// SQLite's count of the transactions, in the file's header.
    changes: [u8; 4],
    /// The write-ahead log, where changes would go first if there is one.
    log: Option<(SystemTime, u64)>,
}

impl Stamp {
    /// The state of the database that `path` belongs to. Take it before reading
    /// anything: a change in between then shows as one.
    pub fn of(path: &Path) -> Option<Stamp> {
        let database = path
            .ancestors()
            .map(|folder| folder.join(".svn").join("wc.db"))
            .find(|database| database.is_file())?;
        let mut open = File::open(&database).ok()?;
        let about = open.metadata().ok()?;
        let mut changes = [0; 4];
        open.seek(SeekFrom::Start(24)).ok()?;
        open.read_exact(&mut changes).ok()?;
        let log = fs::metadata(database.with_file_name("wc.db-wal"))
            .ok()
            .and_then(|log| Some((log.modified().ok()?, log.len())));
        Some(Stamp {
            modified: about.modified().ok()?,
            size: about.len(),
            database,
            changes,
            log,
        })
    }
}
