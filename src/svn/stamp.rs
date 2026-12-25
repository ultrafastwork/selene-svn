//! Noticing that a working copy changed.

use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

/// The state of a working copy's database. Every commit, update or other change to
/// what Subversion knows, in Ultra SVN or in any other client, writes to it. An edit of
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

/// The database of the working copy that `path` is in.
pub fn database(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .map(|folder| folder.join(".svn").join("wc.db"))
        .find(|database| database.is_file())
}

impl Stamp {
    /// The state of the database that `path` belongs to. Take it before reading
    /// anything: a change in between then shows as one.
    pub fn of(path: &Path) -> Option<Stamp> {
        let database = database(path)?;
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

    /// Whether both are of the same working copy.
    pub fn same_copy(&self, other: &Stamp) -> bool {
        self.database == other.database
    }

    /// Whether the database holds every change itself, without a log beside it.
    pub fn is_whole(&self) -> bool {
        self.log.is_none()
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn stamp(changes: u8) -> Stamp {
        Stamp {
            database: PathBuf::from("wc.db"),
            modified: SystemTime::UNIX_EPOCH,
            size: 1,
            changes: [0, 0, 0, changes],
            log: None,
        }
    }

    #[test]
    fn a_database_with_a_log_is_not_whole() {
        let folder = tempfile::tempdir().unwrap();
        let svn = folder.path().join(".svn");
        fs::create_dir(&svn).unwrap();
        fs::write(svn.join("wc.db"), [0; 100]).unwrap();
        let file = folder.path().join("a.txt");
        assert!(Stamp::of(&file).unwrap().is_whole());
        fs::write(svn.join("wc.db-wal"), "log").unwrap();
        assert!(!Stamp::of(&file).unwrap().is_whole());
    }
}
