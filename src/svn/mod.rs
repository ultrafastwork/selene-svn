//! Subversion access. The UI only knows [`SvnBackend`]; [`SvnCli`] implements
//! it by running the official `svn` client.

mod auth;
mod cancel;
mod cleanup;
mod cli;
mod commit;
mod conflict;
mod decode;
mod files;
mod ignore;
mod in_use;
mod lock;
mod log;
mod names;
mod old_texts;
mod plan;
mod probe;
mod recycle;
mod revert;
mod secret;
mod stamp;
mod steps;
mod store;
mod update;
mod xml;

use std::{
    fmt,
    path::{Path, PathBuf},
};

pub use auth::{
    Ask, Before, CertificateProblem, CertificateQuestion, Question, Reply, SignInQuestion, Why,
};
pub use cancel::{Cancel, CancelOnDrop};
pub use cleanup::{Cleaned, CleanupError, CleanupProblem};
pub use cli::{MIN_VERSION, SvnCli};
pub use commit::{CommitError, CommitProblem, CommitProgress, Committed};
pub use conflict::{
    Choice, Conflict, Merged, Part, Resolution, ResolveError, ResolveProblem, Shape, Side,
    has_markers,
};
pub use ignore::{Ignored, Reach, Reason, Rule, RuleChange};
pub use lock::{Held, Holder, Lock, Locked, Outcome, Refusal, can_lock};
pub use log::{LogPart, LogSource, Revision, Touched, TouchedItems};
pub use plan::{Plan, find, is_in};
pub use probe::Certificate;
pub use recycle::{Loose, Recycled};
pub use revert::{RevertError, RevertProblem, Reverted, Seen, Swap, covered};
pub use secret::Secret;
pub use stamp::Stamp;
pub use update::{
    Incoming, IncomingItem, Meets, UpdateError, UpdateProblem, UpdateProgress, Updated,
};

/// Access to a working copy. Calls block, so run them off the UI thread.
pub trait SvnBackend: Send + Sync {
    /// The client's version, for display.
    fn version(&self) -> Version;
    /// Describes the working copy that `path` is in.
    fn info(&self, path: &Path, cancel: &Cancel) -> Result<WorkingCopy, SvnError>;
    /// Reads the local changes and locks under `root`.
    fn look(&self, root: &Path, cancel: &Cancel) -> Result<Status, SvnError>;
    /// Lists the local changes under `root`, sorted by path.
    fn status(&self, root: &Path, cancel: &Cancel) -> Result<Vec<Change>, SvnError> {
        Ok(self.look(root, cancel)?.changes)
    }
    /// Loads what `change` did to its file.
    fn diff(&self, root: &Path, change: &Change, cancel: &Cancel) -> Result<Diff, SvnError>;
    /// Commits exactly the `ticked` changes under `root`, and what [`Plan`] says
    /// they require. Unversioned ones are added first (a folder with all that is
    /// in it), and missing ones deleted. The locks on what was committed are released,
    /// unless `keep_locks` is set.
    ///
    /// It takes no [`Cancel`]: ending `svn` during a commit can leave the working
    /// copy locked, or the commit done with nobody knowing.
    fn commit(
        &self,
        root: &Path,
        ticked: &[Change],
        message: &str,
        keep_locks: bool,
        progress: &dyn Fn(CommitProgress),
    ) -> Result<Committed, CommitError>;
    /// Asks the server what an update would bring. It changes nothing.
    fn incoming(&self, root: &Path, cancel: &Cancel) -> Result<Incoming, UpdateError>;
    /// Of the items that were edited here too, whether each merges without a
    /// conflict. It changes nothing, and leaves some out when there are very many.
    fn merges(
        &self,
        root: &Path,
        incoming: &Incoming,
        cancel: &Cancel,
    ) -> Result<Vec<(String, bool)>, SvnError>;
    /// Loads what the server did to the file of `item`.
    fn incoming_diff(
        &self,
        root: &Path,
        item: &IncomingItem,
        revision: u64,
        cancel: &Cancel,
    ) -> Result<Diff, SvnError>;
    /// Updates `folder`, a path from `root`, to exactly what `incoming` says.
    /// Conflicts stay for the user, with both versions. Cancelling cleans up.
    fn update(
        &self,
        root: &Path,
        folder: &str,
        incoming: &Incoming,
        cancel: &Cancel,
        progress: &dyn Fn(UpdateProgress),
    ) -> Result<Updated, UpdateError>;
    /// Finds the item at `path`, a path from `root`, in the repository. `None` is one
    /// that was never committed. It doesn't ask the server.
    fn log_source(
        &self,
        root: &Path,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<LogSource>, UpdateError>;
    /// Reads up to `limit` revisions of `source`, the newest first, and gives each to
    /// `found` as it arrives. `after` is the oldest one that was read before.
    fn log(
        &self,
        source: &LogSource,
        after: Option<u64>,
        limit: usize,
        cancel: &Cancel,
        found: &mut dyn FnMut(Revision),
    ) -> Result<LogPart, UpdateError>;
    /// Lists what `revision` of `source` changed.
    fn touched(
        &self,
        source: &LogSource,
        revision: u64,
        cancel: &Cancel,
    ) -> Result<TouchedItems, UpdateError>;
    /// Loads what `revision` did to `touched`, one of what [`SvnBackend::touched`]
    /// gives for `source`.
    fn touched_diff(
        &self,
        source: &LogSource,
        revision: u64,
        touched: &Touched,
        cancel: &Cancel,
    ) -> Result<Diff, SvnError>;
    /// Reads the conflict of the item at `path`, a path from `root`.
    fn conflict(&self, root: &Path, path: &str, cancel: &Cancel) -> Result<Conflict, SvnError>;
    /// Puts the result in the file and marks `conflict` as resolved, unless anything
    /// changed since it was read. The versions from before go to a new folder in
    /// `kept`, which it returns.
    ///
    /// It takes no [`Cancel`]: ending `svn` halfway can end the conflict by itself.
    fn resolve(
        &self,
        root: &Path,
        path: &str,
        conflict: &Conflict,
        resolution: &Resolution,
        kept: &Path,
    ) -> Result<PathBuf, ResolveError>;
    /// Takes back `items`, which are what [`covered`] gives for the change at `path`,
    /// unless anything changed since they were listed and `seen` was taken. What it
    /// overwrites or removes goes to a new folder in `kept` first.
    ///
    /// Like the next two, it takes no [`Cancel`]: ending `svn` halfway can leave the
    /// working copy locked, with the rest still to be done by the next cleanup.
    fn revert(
        &self,
        root: &Path,
        path: &str,
        items: &[Change],
        seen: &Seen,
        kept: &Path,
    ) -> Result<Reverted, RevertError>;
    /// Puts lines of the `old` text back in the file of `change`, unless one of the two
    /// texts is no longer what was shown. Every other byte stays.
    fn revert_lines(
        &self,
        root: &Path,
        change: &Change,
        shown: (&str, &str),
        swaps: &[Swap],
        kept: &Path,
    ) -> Result<Reverted, RevertError>;
    /// Asks the user for another sign-in for the server of `root`. It gives whether there
    /// is one.
    fn sign_in(&self, root: &Path, cancel: &Cancel) -> Result<bool, SvnError>;
    /// Brings back what was `reverted`, unless it changed after that.
    fn undo(&self, root: &Path, reverted: &Reverted) -> Result<(), RevertError>;
    /// Finishes what an interrupted operation left, and unlocks the working copy. It
    /// refuses while another Subversion program is at work, and when that is not known
    /// unless the user is `sure`. The files that it changes are copied to a new folder in
    /// `kept` first.
    fn cleanup(&self, root: &Path, sure: bool, kept: &Path) -> Result<Cleaned, CleanupError>;
    /// Lists what isn't versioned, with what is ignored.
    fn loose(&self, root: &Path, cancel: &Cancel) -> Result<Vec<Loose>, SvnError>;
    /// Moves `items` to the Recycle Bin, unless they changed since they were listed.
    /// Nothing is ever deleted for good.
    fn recycle(&self, root: &Path, items: &[Loose]) -> Result<Recycled, SvnError>;
    /// Lists what is ignored, and why.
    fn ignored(&self, root: &Path, cancel: &Cancel) -> Result<Vec<Ignored>, SvnError>;
    /// Adds an ignore rule, or removes it. The other rules stay exactly as they are.
    /// `None` is that there was nothing to do.
    fn change_rule(
        &self,
        root: &Path,
        rule: &Rule,
        add: bool,
    ) -> Result<Option<RuleChange>, RevertError>;
    /// Puts the rules back as they were, unless they changed after that.
    fn undo_rule(&self, root: &Path, change: &RuleChange) -> Result<(), RevertError>;
    /// Lists the files with `svn:needs-lock`, sorted.
    fn needing_lock(&self, root: &Path, cancel: &Cancel) -> Result<Vec<String>, SvnError>;
    /// Locks files on the server. It says for each how that went.
    fn lock(&self, root: &Path, paths: &[String], message: &str) -> Result<Outcome, UpdateError>;
    /// Releases the locks of this working copy.
    fn unlock(&self, root: &Path, paths: &[String]) -> Result<Outcome, UpdateError>;
    /// Takes over locks of others, unless they are no longer the ones that were `shown`.
    fn take_over(
        &self,
        root: &Path,
        shown: &[Locked],
        message: &str,
    ) -> Result<Outcome, UpdateError>;
    /// Breaks locks of others, unless they are no longer the ones that were `shown`.
    fn break_locks(&self, root: &Path, shown: &[Locked]) -> Result<Outcome, UpdateError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// Reads the leading `major.minor.patch` of `svn --version --quiet`.
    pub fn parse(text: &str) -> Option<Version> {
        let mut parts = text.trim().splitn(3, '.').map(|part| {
            let digits = part
                .find(|c: char| !c.is_ascii_digit())
                .unwrap_or(part.len());
            part[..digits].parse().ok()
        });
        Some(Version(parts.next()??, parts.next()??, parts.next()??))
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// What `svn status` says about a working copy, without asking the server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Sorted by path.
    pub changes: Vec<Change>,
    /// An operation is changing the working copy, or was cut off.
    pub locked: bool,
    /// The files that this working copy has locked, sorted by path.
    pub held: Vec<Held>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkingCopy {
    /// The folder that was opened.
    pub path: PathBuf,
    pub url: String,
    /// The URL from the repository's root, such as `^/trunk`.
    pub relative_url: String,
    pub revision: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChangeKind {
    #[default]
    Modified,
    Added,
    Deleted,
    Replaced,
    Conflicted,
    /// One of the files Subversion puts beside a conflict until it is resolved.
    BesideConflict,
    Unversioned,
    Missing,
    Obstructed,
    /// A folder whose update or checkout was interrupted. Subversion marks it as it
    /// marks a missing one, but deleting it would delete it for everybody.
    Incomplete,
    /// Only the properties changed.
    Properties,
}

impl ChangeKind {
    /// The letter `svn status` shows.
    pub fn letter(self) -> &'static str {
        match self {
            ChangeKind::Modified => "M",
            ChangeKind::Added => "A",
            ChangeKind::Deleted => "D",
            ChangeKind::Replaced => "R",
            ChangeKind::Conflicted => "C",
            ChangeKind::Unversioned | ChangeKind::BesideConflict => "?",
            ChangeKind::Missing | ChangeKind::Incomplete => "!",
            ChangeKind::Obstructed => "~",
            ChangeKind::Properties => "P",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ChangeKind::Modified => "Modified",
            ChangeKind::Added => "Added",
            ChangeKind::Deleted => "Deleted",
            ChangeKind::Replaced => "Replaced",
            ChangeKind::Conflicted => "Conflicted",
            ChangeKind::BesideConflict => "Part of a conflict",
            ChangeKind::Unversioned => "Unversioned",
            ChangeKind::Missing => "Missing",
            ChangeKind::Obstructed => "Obstructed",
            ChangeKind::Incomplete => "Incomplete",
            ChangeKind::Properties => "Properties changed",
        }
    }

    /// Whether Ultra SVN can take it back.
    pub fn can_revert(self) -> bool {
        self.can_commit() && self != ChangeKind::Unversioned
    }

    pub fn can_commit(self) -> bool {
        !matches!(
            self,
            ChangeKind::Conflicted
                | ChangeKind::BesideConflict
                | ChangeKind::Obstructed
                | ChangeKind::Incomplete
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Change {
    /// The path from the opened folder, with `/` separators; `.` is the folder.
    pub path: String,
    pub kind: ChangeKind,
    /// The properties changed too.
    pub properties: bool,
    /// Added with history (a copy or a move).
    pub copied: bool,
    /// Where a moved item was, and where it is now.
    pub moved_from: Option<Box<str>>,
    pub moved_to: Option<Box<str>>,
}

impl Change {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The folder part of the path; empty at the top.
    pub fn folder(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(folder, _)| folder)
    }

    pub fn on_disk(&self, root: &Path) -> PathBuf {
        if self.path == "." {
            root.to_path_buf()
        } else {
            root.join(&self.path)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Diff {
    Text {
        old: String,
        new: String,
    },
    /// `svn diff --properties-only`, as Subversion writes it.
    Properties(String),
    /// Why there is no text to show.
    Notice(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SvnError {
    ClientMissing,
    ClientTooOld(Version),
    NotAWorkingCopy(PathBuf),
    Cancelled,
    TooLarge,
    /// Subversion reported an error.
    Failed(String),
    Io(String),
    BadOutput(String),
}

impl fmt::Display for SvnError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SvnError::ClientMissing => write!(
                f,
                "svn.exe was not found. Run the TortoiseSVN installer again, choose Modify, and turn on \"command line client tools\"."
            ),
            SvnError::ClientTooOld(found) => write!(
                f,
                "Subversion {found} is too old for Ultra SVN. Install {MIN_VERSION} or later, such as the newest TortoiseSVN with its \"command line client tools\"."
            ),
            SvnError::NotAWorkingCopy(path) => {
                write!(f, "{} is not a Subversion working copy.", path.display())
            }
            SvnError::Cancelled => write!(f, "Cancelled."),
            SvnError::TooLarge => write!(f, "This file is too large to compare here."),
            SvnError::Failed(message) => write!(f, "{message}"),
            SvnError::Io(message) => write!(f, "Could not run Subversion: {message}"),
            SvnError::BadOutput(message) => {
                write!(f, "Could not read Subversion's output: {message}")
            }
        }
    }
}

impl std::error::Error for SvnError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_parse_and_order() {
        assert_eq!(Version::parse("1.15.0\r\n"), Some(Version(1, 15, 0)));
        assert_eq!(Version::parse("1.14.5-SlikSvn"), Some(Version(1, 14, 5)));
        assert_eq!(Version::parse("1.14"), None);
        assert_eq!(Version::parse("svn"), None);
        assert!(Version(1, 9, 12) < Version(1, 14, 0));
    }

    #[test]
    fn paths_split_into_name_and_folder() {
        let change = |path: &str| Change {
            path: path.into(),
            ..Change::default()
        };
        assert_eq!(change("src/ui/app.rs").file_name(), "app.rs");
        assert_eq!(change("src/ui/app.rs").folder(), "src/ui");
        assert_eq!(change("app.rs").folder(), "");
        assert_eq!(change(".").on_disk(Path::new("root")), Path::new("root"));
    }
}
