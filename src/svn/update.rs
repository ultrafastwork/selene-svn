//! What an update will bring, and updating.

use std::{
    ffi::OsStr,
    fmt,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::Path,
    sync::PoisonError,
};

use super::{
    Cancel, Change, ChangeKind, CommitProblem, Diff, SvnBackend, SvnError,
    auth::Auth,
    cleanup,
    cli::{Place, SvnCli, local, read_limited, target},
    commit,
    lock::{Locked, locked},
    names,
    plan::find,
    stamp::Stamp,
    xml,
};

/// How many files are checked for whether their changes merge. Each takes a process
/// and a question to the server.
const MAX_CHECKS: usize = 100;

/// What an update to `revision` will bring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Incoming {
    /// The newest revision when the server was asked.
    pub revision: u64,
    /// Sorted by path.
    pub items: Vec<IncomingItem>,
    /// There are externals, which are left alone.
    pub externals: bool,
    /// Who has locked what, sorted by path.
    pub locks: Vec<Locked>,
    stamp: Option<Stamp>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncomingItem {
    /// What the server did, in the same words as a local change.
    pub change: Change,
    pub meets: Meets,
    /// The revision it has now; 0 for a new item.
    base: u64,
}

/// What an incoming change finds in the working copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Meets {
    /// Nothing that is in its way.
    Nothing,
    /// The same item was edited here too. [`SvnCli`] can say whether they merge.
    Edits,
    /// It becomes a conflict.
    Conflict,
    /// It is in conflict already, so Subversion leaves it out.
    Unresolved,
}

/// How far an update is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UpdateProgress {
    pub done: usize,
    /// The item that was done last.
    pub path: String,
}

/// An update that went through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Updated {
    pub conflicts: usize,
    /// Items that were left out.
    pub skipped: usize,
    /// Files that this working copy had locked, and has no longer: someone took over or
    /// broke the lock.
    pub lost: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateProblem {
    Authentication,
    /// The server knows the user, who may not do this.
    Forbidden,
    Certificate,
    Network,
    /// The working copy is locked by another operation, or by one that was cut off.
    WorkingCopyLocked,
    /// The working copy is not what it was when the server was asked.
    Changed,
    /// `svn` can't take this name.
    Name,
    /// The user stopped it, and the working copy is in order.
    Stopped,
    /// The user stopped it, and a file it brought is in the way of the next update.
    LeftBehind,
    /// The user stopped it, and cleaning up after it failed.
    NotCleaned,
    Other,
}

impl UpdateProblem {
    /// What happened and what to do about it.
    pub fn explanation(self) -> &'static str {
        match self {
            UpdateProblem::Authentication => {
                "The server asks for a sign-in, and it got none that it accepts. Try again to sign in."
            }
            UpdateProblem::Forbidden => {
                "You are not allowed to do this. Ask whoever runs the server for access, or sign in as someone else."
            }
            UpdateProblem::Certificate => {
                "The server's certificate can't be verified, and you haven't trusted it. Try again to look at it."
            }
            UpdateProblem::Network => {
                "The server can't be reached. Check your connection, then try again."
            }
            UpdateProblem::WorkingCopyLocked => {
                "The working copy is locked. An earlier operation was interrupted, or another Subversion program is at work."
            }
            UpdateProblem::Changed => {
                "The working copy changed since this list was read, so nothing was updated. Check the new list, then update again."
            }
            UpdateProblem::Name => {
                "svn can't read this folder's name with your Windows language settings, so nothing was updated. Update the whole working copy instead."
            }
            UpdateProblem::Stopped => {
                "Stopped. What had already arrived stays, and the working copy is in order. Update again to get the rest."
            }
            UpdateProblem::LeftBehind => {
                "Stopped, but this new file was left behind. It will conflict when you update again. Delete it first, unless it is yours."
            }
            UpdateProblem::NotCleaned => {
                "Stopped, but the working copy is still locked. Clean up, then update again."
            }
            UpdateProblem::Other => "Subversion reported a problem.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateError {
    pub problem: UpdateProblem,
    /// Subversion's own words, or the path it is about.
    pub detail: String,
}

impl UpdateError {
    fn new(problem: UpdateProblem, detail: impl Into<String>) -> UpdateError {
        UpdateError {
            problem,
            detail: detail.into(),
        }
    }
}

impl From<SvnError> for UpdateError {
    fn from(error: SvnError) -> UpdateError {
        let SvnError::Failed(text) = error else {
            return UpdateError::new(UpdateProblem::Other, error.to_string());
        };
        let found = CommitProblem::of(&text);
        let problem = match found {
            CommitProblem::Certificate => UpdateProblem::Certificate,
            CommitProblem::Forbidden => UpdateProblem::Forbidden,
            CommitProblem::Authentication => UpdateProblem::Authentication,
            CommitProblem::Network => UpdateProblem::Network,
            CommitProblem::WorkingCopyLocked => UpdateProblem::WorkingCopyLocked,
            _ => UpdateProblem::Other,
        };
        UpdateError::new(problem, commit::detail(found, &text))
    }
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n{}", self.problem.explanation(), self.detail)
    }
}

impl std::error::Error for UpdateError {}

pub(super) fn incoming(
    svn: &SvnCli,
    root: &Path,
    cancel: &Cancel,
) -> Result<Incoming, UpdateError> {
    let stamp = Stamp::of(root);
    let args = [
        "status",
        "--show-updates",
        "--ignore-externals",
        "--xml",
        "--non-interactive",
        ".",
    ];
    let found = svn.ask(Place::Copy(root), Some(root), &args, cancel, |out| {
        xml::updates(BufReader::with_capacity(64 * 1024, out), root)
    })?;
    let locals = found.locals;
    let items = found
        .items
        .into_iter()
        // A folder is reported when anything in it changed.
        .filter(|(change, _)| change.kind != ChangeKind::Modified || !change.on_disk(root).is_dir())
        .map(|(change, base)| IncomingItem {
            meets: meets(&change, &locals),
            change,
            base,
        })
        .collect();
    Ok(Incoming {
        revision: found.revision,
        items,
        externals: found.externals,
        locks: locked(found.locks),
        stamp,
    })
}

/// What `incoming` finds among `locals`, which are sorted by path.
fn meets(incoming: &Change, locals: &[Change]) -> Meets {
    use ChangeKind::*;
    let path = incoming.path.as_str();
    let local = |path: &str| find(locals, path).map(|at| locals[at].kind);
    let own = local(path);
    let folders = || path.match_indices('/').map(|(end, _)| &path[..end]);
    if own == Some(Conflicted) || folders().any(|f| local(f) == Some(Conflicted)) {
        return Meets::Unresolved;
    }
    if folders().any(|f| {
        matches!(
            local(f),
            Some(Deleted | Replaced | Unversioned | Obstructed)
        )
    }) {
        return Meets::Conflict;
    }
    match (own, incoming.kind) {
        (Some(Deleted), Deleted) | (Some(Missing | Incomplete), _) => Meets::Nothing,
        (Some(Unversioned), kind) if kind != Added => Meets::Nothing,
        (Some(Modified | Properties | Added), Modified | Properties) => Meets::Edits,
        (Some(_), _) => Meets::Conflict,
        (None, Deleted | Replaced) => {
            let inside = format!("{path}/");
            let first = locals.partition_point(|c| c.path.as_str() < inside.as_str());
            let edited = locals[first..]
                .iter()
                .take_while(|c| c.path.starts_with(&inside))
                .any(|c| !matches!(c.kind, Unversioned | Missing | Incomplete));
            if edited {
                Meets::Conflict
            } else {
                Meets::Nothing
            }
        }
        (None, _) => Meets::Nothing,
    }
}

/// Which of the items edited on both sides merge without a conflict, by path. Those
/// past [`MAX_CHECKS`] are left out.
pub(super) fn merges(
    svn: &SvnCli,
    root: &Path,
    incoming: &Incoming,
    cancel: &Cancel,
) -> Result<Vec<(String, bool)>, SvnError> {
    let edited = incoming.items.iter().filter(|i| i.meets == Meets::Edits);
    edited
        .take(MAX_CHECKS)
        .map(|item| {
            // It can't take a name with an `@` as the file to merge into. Without one,
            // it takes the file of the same name in the folder where it runs.
            let folder = root.join(item.change.folder());
            let source = target(&folder, item.change.file_name());
            let range = format!("{}:{}", item.base, incoming.revision);
            let args = [
                OsStr::new("merge"),
                // It changes nothing.
                OsStr::new("--dry-run"),
                OsStr::new("--non-interactive"),
                OsStr::new("--ignore-ancestry"),
                OsStr::new("--depth"),
                OsStr::new("empty"),
                OsStr::new("--revision"),
                OsStr::new(&range),
                &source,
            ];
            let output = svn.ask(
                Place::Copy(root),
                Some(&folder),
                &args,
                cancel,
                read_limited,
            )?;
            let conflict = names::decode(&output).contains("Summary of conflicts:");
            Ok((item.change.path.clone(), !conflict))
        })
        .collect()
}

/// What `item` will do to its file, without the local changes to it.
pub(super) fn diff(
    svn: &SvnCli,
    root: &Path,
    item: &IncomingItem,
    revision: u64,
    cancel: &Cancel,
) -> Result<Diff, SvnError> {
    let change = &item.change;
    let kind = change.kind;
    if kind == ChangeKind::Properties {
        return svn.properties(root, &change.path, Some(revision), cancel);
    }
    if change.on_disk(root).is_dir() {
        return Ok(Diff::Notice(format!("{} folder", kind.label())));
    }
    let old = match kind {
        ChangeKind::Added => Ok(Vec::new()),
        _ => svn.base(root, &change.path, cancel),
    };
    let new = match kind {
        ChangeKind::Deleted => Ok(Vec::new()),
        _ => theirs(svn, root, change, revision, cancel, read_limited),
    };
    SvnCli::compare(kind, old, new)
}

/// Reads the text of a file in `revision`.
fn theirs<T>(
    svn: &SvnCli,
    root: &Path,
    change: &Change,
    revision: u64,
    cancel: &Cancel,
    read: impl FnMut(&mut dyn Read) -> Result<T, SvnError>,
) -> Result<T, SvnError> {
    let place = if change.kind == ChangeKind::Modified {
        target(root, &change.path)
    } else {
        // Its history doesn't lead there from the file that is here, if there is one.
        url(svn, root, &change.path, revision, cancel)?.into()
    };
    let revision = revision.to_string();
    let args = [
        OsStr::new("cat"),
        OsStr::new("--non-interactive"),
        OsStr::new("--revision"),
        OsStr::new(&revision),
        &place,
    ];
    svn.ask(Place::Copy(root), Some(root), &args, cancel, read)
}

/// The URL of a path that may not be in the working copy yet, from the nearest
/// folder that is.
fn url(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    revision: u64,
    cancel: &Cancel,
) -> Result<String, SvnError> {
    let mut folder = path;
    loop {
        folder = folder.rsplit_once('/').map_or("", |(parent, _)| parent);
        match svn.info(&root.join(folder), cancel) {
            Ok(info) => {
                let rest = path[folder.len()..].trim_start_matches('/');
                return Ok(format!("{}/{}@{revision}", info.url, encode(rest)));
            }
            // It is not there, or it is something else of the same name.
            Err(SvnError::NotAWorkingCopy(_) | SvnError::Failed(_)) if !folder.is_empty() => {}
            Err(error) => return Err(error),
        }
    }
}

/// `path` with the characters a URL can't hold as `%20` and the like.
pub(super) fn encode(path: &str) -> String {
    let mut url = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            url.push(byte.into());
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// Updates `folder` to the revision of `incoming`, and never to another one: nothing
/// comes that was not shown.
pub(super) fn update(
    svn: &SvnCli,
    root: &Path,
    folder: &str,
    incoming: &Incoming,
    cancel: &Cancel,
    progress: &dyn Fn(UpdateProgress),
) -> Result<Updated, UpdateError> {
    // After a commit, or an update in another client, items can be newer than that
    // revision. This would take them back to it.
    let mut expected = incoming.stamp.clone();
    {
        let refused = svn.refused.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some((before, after)) = &*refused
            && expected.as_ref() == Some(before)
        {
            expected = Some(after.clone());
        }
    }
    if expected.is_none() || Stamp::of(root) != expected {
        return Err(UpdateError::new(UpdateProblem::Changed, ""));
    }
    let path = if folder == "." {
        ".".into()
    } else {
        let readable = local(root, folder);
        if readable.to_str().and_then(names::encode).is_none() {
            return Err(UpdateError::new(UpdateProblem::Name, folder));
        }
        target(root, folder)
    };
    let revision = incoming.revision.to_string();
    let mut args = vec![
        OsStr::new("update"),
        OsStr::new("--non-interactive"),
        // Both versions of a conflict are kept, and nobody's is chosen.
        OsStr::new("--accept"),
        OsStr::new("postpone"),
        OsStr::new("--ignore-externals"),
        OsStr::new("--revision"),
        OsStr::new(&revision),
    ];
    if !root.join(folder).exists() {
        args.push(OsStr::new("--parents"));
    }
    args.push(&path);
    let result = loop {
        let access = svn.access(Place::Copy(root), cancel)?;
        let read = |out: &mut dyn Read| read(out, progress);
        let error = match svn.run_as(&access, Some(root), &args, cancel, read) {
            Ok(done) => {
                svn.auth.accepted(&access);
                break Ok(done);
            }
            Err(error) => error,
        };
        // Refused, it still wrote to the database. Nothing else may until it runs again,
        // however long the user takes to sign in.
        let after = Stamp::of(root);
        if Auth::is_refusal(&error) {
            *svn.refused.lock().unwrap_or_else(PoisonError::into_inner) =
                incoming.stamp.clone().zip(after.clone());
        }
        if let Err(error) = svn.settle(Place::Copy(root), access, error, cancel) {
            break Err(error);
        }
        if Stamp::of(root) != after {
            return Err(UpdateError::new(UpdateProblem::Changed, ""));
        }
    };
    match result {
        Err(SvnError::Cancelled) => Err(stopped(svn, root, incoming)),
        result => Ok(result?),
    }
}

/// Ending `svn` leaves the working copy locked, with its last steps in a list.
/// Cleaning up does them and unlocks it.
fn stopped(svn: &SvnCli, root: &Path, incoming: &Incoming) -> UpdateError {
    if let Err(error) = cleanup::after(svn, root, None) {
        return UpdateError::new(UpdateProblem::NotCleaned, error.detail);
    }
    match remove_unrecorded(svn, root, incoming) {
        Ok(None) => UpdateError::new(UpdateProblem::Stopped, ""),
        Ok(Some(left)) => UpdateError::new(UpdateProblem::LeftBehind, left),
        Err(error) => UpdateError::new(UpdateProblem::NotCleaned, error.to_string()),
    }
}

/// `svn` puts a new file in its place just before it records it. Ended in between, it
/// leaves one that looks like the user's own, and the next update would make a conflict
/// of it. This removes it, or says which one it could not.
///
/// Nothing of the user's can go: there was nothing at that path when the server was
/// asked, and only what is the same as on the server is removed.
fn remove_unrecorded(
    svn: &SvnCli,
    root: &Path,
    incoming: &Incoming,
) -> Result<Option<String>, SvnError> {
    let mut left = None;
    for local in svn.status(root, &Cancel::default())? {
        let brought = local.kind == ChangeKind::Unversioned
            && incoming
                .items
                .binary_search_by(|i| i.change.path.cmp(&local.path))
                .is_ok_and(|at| {
                    let item = &incoming.items[at];
                    item.change.kind == ChangeKind::Added && item.meets == Meets::Nothing
                });
        if !brought {
            continue;
        }
        let path = local.on_disk(root);
        let removed = if path.is_dir() {
            // Only an empty folder can be removed like this.
            fs::remove_dir(&path).is_ok()
        } else {
            let added = Change {
                kind: ChangeKind::Added,
                ..local.clone()
            };
            let cancel = Cancel::default();
            let same = theirs(svn, root, &added, incoming.revision, &cancel, |out| {
                same_text(out, &path).map_err(|e| SvnError::Io(e.to_string()))
            });
            same == Ok(true) && fs::remove_file(&path).is_ok()
        };
        if !removed {
            left = Some(local.path);
        }
    }
    Ok(left)
}

/// Whether `out` gives exactly what is in the file at `path`.
fn same_text(out: &mut dyn Read, path: &Path) -> io::Result<bool> {
    let mut theirs = BufReader::new(out);
    let mut here = BufReader::new(File::open(path)?);
    loop {
        let (a, b) = (theirs.fill_buf()?, here.fill_buf()?);
        let length = a.len().min(b.len());
        if length == 0 {
            return Ok(a.is_empty() && b.is_empty());
        }
        if a[..length] != b[..length] {
            return Ok(false);
        }
        theirs.consume(length);
        here.consume(length);
    }
}

/// Reads `svn update`'s output as it comes.
fn read(out: &mut dyn Read, progress: &dyn Fn(UpdateProgress)) -> Result<Updated, SvnError> {
    let mut out = BufReader::new(out);
    let mut updated = Updated::default();
    let mut done = 0;
    let mut line = Vec::new();
    loop {
        line.clear();
        let length = out
            .read_until(b'\n', &mut line)
            .map_err(|e| SvnError::Io(e.to_string()))?;
        if length == 0 {
            return Ok(updated);
        }
        if let Some(path) = item(&line) {
            done += 1;
            let path = names::decode(path).trim_end().replace('\\', "/");
            if line[..4].contains(&b'B') {
                updated.lost.push(path.clone());
            }
            progress(UpdateProgress { done, path });
            continue;
        }
        let text = String::from_utf8_lossy(&line);
        if let Some((what, count)) = text.trim().split_once(": ") {
            let count: Option<usize> = count.split(' ').next().and_then(|c| c.parse().ok());
            match (what, count) {
                ("Text conflicts" | "Property conflicts" | "Tree conflicts", Some(count)) => {
                    updated.conflicts += count;
                }
                ("Skipped paths", Some(count)) => updated.skipped += count,
                _ => {}
            }
        }
    }
}

/// The path in a line such as `U    src/main.rs`, whose first four letters say what
/// happened to the text, the properties, the lock and the tree.
fn item(line: &[u8]) -> Option<&[u8]> {
    let (letters, rest) = line.split_at_checked(4)?;
    let path = rest.strip_prefix(b" ")?;
    let known = letters.iter().all(|l| b" ADUCGERB".contains(l));
    (known && letters != b"    ").then_some(path)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change {
            path: path.to_owned(),
            kind,
            ..Change::default()
        }
    }

    #[test]
    fn what_is_in_the_way_is_known_before() {
        use ChangeKind::*;
        let locals = [
            change("both.txt", Modified),
            change("fight", Conflicted),
            change("gone", Deleted),
            change("lost.txt", Missing),
            change("mine.txt", Unversioned),
            change("old/edited.txt", Modified),
            change("older/note.txt", Unversioned),
        ];
        for (path, kind, expected) in [
            ("both.txt", Modified, Meets::Edits),
            ("both.txt", Deleted, Meets::Conflict),
            ("fight/a.txt", Modified, Meets::Unresolved),
            ("gone", Deleted, Meets::Nothing),
            ("gone/a.txt", Modified, Meets::Conflict),
            ("lost.txt", Modified, Meets::Nothing),
            ("mine.txt", Added, Meets::Conflict),
            ("old", Deleted, Meets::Conflict),
            // An unversioned file stays where it is.
            ("older", Deleted, Meets::Nothing),
            ("other.txt", Modified, Meets::Nothing),
        ] {
            assert_eq!(
                meets(&change(path, kind), &locals),
                expected,
                "{path} {kind:?}"
            );
        }
    }

    #[test]
    fn output_is_counted() {
        let output = "Updating '.':\r\nRestored 'miss.txt'\r\nU    a.txt\r\n   C gone\r\n\
            C    src\\b c.txt\r\n UU  dir\r\nB    lock.txt\r\nSkipped 'x' -- Node remains in conflict\r\n\
            Updated to revision 2.\r\nSummary of conflicts:\r\n  Text conflicts: 1\r\n  \
            Tree conflicts: 2 remaining (and 1 resolved)\r\n  Skipped paths: 1\r\n";
        let seen = RefCell::new(Vec::new());
        let updated = read(&mut output.as_bytes(), &|p| {
            seen.borrow_mut().push((p.done, p.path));
        })
        .unwrap();
        assert_eq!(
            updated,
            Updated {
                conflicts: 3,
                skipped: 1,
                lost: vec!["lock.txt".to_owned()],
            }
        );
        let expected = ["a.txt", "gone", "src/b c.txt", "dir", "lock.txt"];
        let expected: Vec<_> = (1..).zip(expected.map(str::to_owned)).collect();
        assert_eq!(seen.into_inner(), expected);
    }

    #[test]
    fn errors_say_what_to_do() {
        let problem = |text: &str| UpdateError::from(SvnError::Failed(text.to_owned())).problem;
        assert_eq!(
            problem(
                "E170013: Unable to connect to a repository\nE230001: Server SSL certificate verification failed"
            ),
            UpdateProblem::Certificate
        );
        assert_eq!(
            problem(
                "E170013: Unable to connect to a repository\nE215004: No more credentials or we tried too many times."
            ),
            UpdateProblem::Authentication
        );
        assert_eq!(
            problem("E170013: Unable to connect to a repository\nE730061: refused"),
            UpdateProblem::Network
        );
        assert_eq!(
            problem("E155004: Working copy locked"),
            UpdateProblem::WorkingCopyLocked
        );
    }

    #[test]
    fn urls_hold_any_name() {
        assert_eq!(encode("a b/icon@2x é.txt"), "a%20b/icon%402x%20%C3%A9.txt");
    }
}
