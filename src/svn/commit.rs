//! Committing with the `svn` client.

use std::{
    collections::HashSet,
    ffi::OsStr,
    fmt,
    io::{self, BufRead, BufReader, Write},
    path::Path,
};

use tempfile::NamedTempFile;

use super::{
    Cancel, Change, ChangeKind, Plan, SvnBackend, SvnError, auth, cleanup,
    cli::{Place, Running, SvnCli, failure},
    lock, names,
    plan::{find, is_in},
};

/// How far a commit is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitProgress {
    /// Reading the status, adding and deleting.
    Preparing,
    /// `done` of `total` items were announced to the server.
    Items { done: usize, total: usize },
    /// The content of this many files was sent, or is being sent.
    Files(usize),
    /// The server makes the revision.
    Finishing,
}

/// A commit that went through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Committed {
    /// `None` when nothing was left to commit.
    pub revision: Option<u64>,
    /// What went wrong after the revision was made, such as a failing hook.
    pub warning: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommitProblem {
    OutOfDate,
    Authentication,
    /// The server knows the user, who may not do this.
    Forbidden,
    /// The server's certificate can't be verified.
    Certificate,
    /// The working copy is locked by another operation, or by one that was cut off.
    WorkingCopyLocked,
    /// Somebody else holds a lock on a file.
    FileLocked,
    /// Somebody else has the lock that this working copy had.
    LockTaken,
    Hook,
    Conflict,
    Network,
    /// The connection ended while the server was finishing: it may have worked.
    Unknown,
    /// An item is not what it was when it was ticked.
    Changed,
    /// `svn` can't take this name.
    Name,
    Other,
}

impl CommitProblem {
    /// What happened and what to do about it.
    pub fn explanation(self) -> &'static str {
        match self {
            CommitProblem::OutOfDate => {
                "Someone committed a newer version first. Update the working copy, then commit again."
            }
            CommitProblem::Authentication => {
                "The server asks for a sign-in, and it got none that it accepts. Commit again to sign in."
            }
            CommitProblem::Forbidden => {
                "You are not allowed to commit here. Ask whoever runs the server for access, or sign in as someone else."
            }
            CommitProblem::Certificate => {
                "The server's certificate can't be verified, and you haven't trusted it. Commit again to look at it."
            }
            CommitProblem::WorkingCopyLocked => {
                "The working copy is locked. An earlier operation was interrupted, or another Subversion program is at work. Your message and your ticks stay."
            }
            CommitProblem::FileLocked => {
                "Someone else has locked a file you are committing, so nothing was committed. Ask them to release the lock, then commit again."
            }
            CommitProblem::LockTaken => {
                "Your lock was taken over: someone else has it now, so nothing was committed. Your changes are still here. Talk to them before you commit this file."
            }
            CommitProblem::Hook => "The repository's rules rejected this commit.",
            CommitProblem::Conflict => "There is a conflict. Resolve it, then commit again.",
            CommitProblem::Network => {
                "The server can't be reached. Check your connection, then commit again."
            }
            CommitProblem::Unknown => {
                "The connection ended before the server answered. The commit may have worked: check the repository's log before you commit again."
            }
            CommitProblem::Changed => {
                "Something changed since the list was read, so nothing was committed. Check the list, then commit again."
            }
            CommitProblem::Name => {
                "svn can't read this name with your Windows language settings, so nothing was committed. Untick it, or turn on \"Use Unicode UTF-8 for worldwide language support\" in Windows."
            }
            CommitProblem::Other => "The commit failed.",
        }
    }

    /// Reads the codes in Subversion's error text.
    pub(super) fn of(text: &str) -> CommitProblem {
        let has = |codes: &[&str]| codes.iter().any(|code| text.contains(code));
        if has(&["E165001"]) {
            CommitProblem::Hook
        } else if has(&["E155015"]) {
            CommitProblem::Conflict
        } else if has(&["E195022", "E160035", "E160037", "E160038", "E160039"]) {
            CommitProblem::FileLocked
        } else if has(&["E155011", "E160024", "E160028", "E170004"]) {
            CommitProblem::OutOfDate
        } else if auth::is_certificate(text) {
            CommitProblem::Certificate
        } else if auth::needs_sign_in(text) {
            CommitProblem::Authentication
        } else if auth::is_forbidden(text) {
            CommitProblem::Forbidden
        } else if cleanup::is_locked(text) {
            CommitProblem::WorkingCopyLocked
        } else if has(&[
            "E170013", "E175002", "E175012", "E210002", "E120", "E670", "E730", "E731",
        ]) {
            CommitProblem::Network
        } else {
            CommitProblem::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommitError {
    pub problem: CommitProblem,
    /// Subversion's own words, or the path it is about.
    pub detail: String,
    /// What was added before the commit failed. It stays added.
    pub added: Vec<String>,
}

impl CommitError {
    fn new(problem: CommitProblem, detail: impl Into<String>) -> CommitError {
        CommitError {
            problem,
            detail: detail.into(),
            added: Vec::new(),
        }
    }
}

impl From<SvnError> for CommitError {
    fn from(error: SvnError) -> CommitError {
        match error {
            SvnError::Failed(text) => {
                let problem = CommitProblem::of(&text);
                CommitError::new(problem, detail(problem, &text))
            }
            error => CommitError::new(CommitProblem::Other, error.to_string()),
        }
    }
}

impl From<io::Error> for CommitError {
    fn from(error: io::Error) -> CommitError {
        CommitError::new(CommitProblem::Other, error.to_string())
    }
}

impl fmt::Display for CommitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n{}", self.problem.explanation(), self.detail)
    }
}

impl std::error::Error for CommitError {}

/// The part of Subversion's error text that says something.
pub(super) fn detail(problem: CommitProblem, text: &str) -> String {
    let mut lines: Vec<&str> = text
        .lines()
        .map(|line| match line.split_once(": ") {
            // The codes help to search for an error that has no explanation.
            Some((code, rest)) if problem != CommitProblem::Other && is_code(code) => rest,
            _ => line,
        })
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.ends_with("Commit failed (details follow):"))
        .collect();
    if problem == CommitProblem::Hook
        && let Some(at) = lines
            .iter()
            .position(|line| line.ends_with("with output:"))
            .filter(|at| at + 1 < lines.len())
    {
        lines.drain(..=at);
    }
    lines.dedup();
    lines.join("\n")
}

fn is_code(text: &str) -> bool {
    text.strip_prefix('E')
        .is_some_and(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_digit()))
}

pub(super) fn commit(
    svn: &SvnCli,
    root: &Path,
    ticked: &[Change],
    message: &str,
    keep_locks: bool,
    progress: &dyn Fn(CommitProgress),
) -> Result<Committed, CommitError> {
    progress(CommitProgress::Preparing);
    let status = svn.look(root, &Cancel::default())?;
    let changes = status.changes;
    check_unchanged(&changes, ticked.iter())?;
    let paths: HashSet<&str> = ticked.iter().map(|c| c.path.as_str()).collect();
    let plan = Plan::new(&changes, |c| paths.contains(c.path.as_str()));
    let of = |items: &[usize]| -> Vec<&Change> { items.iter().map(|at| &changes[*at]).collect() };
    let items = of(&plan.items);
    let (add, delete) = (of(&plan.add), of(&plan.delete));
    // Every name is checked before anything is touched.
    targets(root, &items)?;

    // First, so a file renamed only in upper and lower case makes way for itself.
    if !delete.is_empty() {
        // The files are gone already. `--keep-local` leaves alone one that came
        // back, or one whose name differs only in case.
        schedule(svn, root, &["delete", "--keep-local"], &delete)?;
    }
    let mut added = Vec::new();
    let scheduled = if add.is_empty() {
        Ok(())
    } else {
        schedule(svn, root, &["add"], &add)
    };
    let now = if add.is_empty() && delete.is_empty() {
        None
    } else {
        Some(svn.status(root, &Cancel::default())?)
    };
    if let Some(now) = &now {
        added = new_in(now, &add);
    }
    let result = scheduled.and_then(|()| {
        let items: Vec<&Change> = match &now {
            // A deleted item that was never committed has nothing left to commit.
            Some(now) => items
                .iter()
                .filter(|c| c.kind != ChangeKind::Unversioned)
                .filter_map(|c| find(now, &c.path).map(|at| &now[at]))
                .chain(added.iter().copied())
                .collect(),
            None => items,
        };
        if items.is_empty() {
            return Ok(Committed::default());
        }
        send(svn, root, &items, message, keep_locks, progress)
    });
    result
        .map_err(|mut error| {
            if error.problem == CommitProblem::FileLocked
                && lock::was_taken(&error.detail, &status.held)
            {
                error.problem = CommitProblem::LockTaken;
            }
            error
        })
        .map_err(|error| CommitError {
            added: added.iter().map(|c| c.path.clone()).collect(),
            ..error
        })
}

/// Refuses to commit what the user has not seen: a file ticked as modified that
/// has since gone missing would be deleted from the repository.
fn check_unchanged<'a>(
    changes: &[Change],
    ticked: impl Iterator<Item = &'a Change>,
) -> Result<(), CommitError> {
    use ChangeKind::{Modified, Properties};
    for was in ticked {
        let Some(now) = find(changes, &was.path).map(|at| &changes[at]) else {
            continue; // Reverted or committed meanwhile: there is nothing to do.
        };
        let same = now.kind == was.kind
            || matches!(
                (was.kind, now.kind),
                (Modified | Properties, Modified | Properties)
            );
        if !same || !now.kind.can_commit() {
            return Err(CommitError::new(
                CommitProblem::Changed,
                format!(
                    "{} was \"{}\" and is now \"{}\".",
                    now.path,
                    was.kind.label(),
                    now.kind.label()
                ),
            ));
        }
    }
    Ok(())
}

/// What was added at and under the paths of `add`.
fn new_in<'a>(now: &'a [Change], add: &[&Change]) -> Vec<&'a Change> {
    let folders: HashSet<&str> = add.iter().map(|c| c.path.as_str()).collect();
    now.iter()
        .filter(|c| c.kind == ChangeKind::Added)
        .filter(|c| {
            folders.contains(c.path.as_str())
                || c.path
                    .match_indices('/')
                    .any(|(end, _)| folders.contains(&c.path[..end]))
        })
        .inspect(|c| debug_assert!(add.iter().any(|folder| is_in(&c.path, &folder.path))))
        .collect()
}

/// Runs `svn add` or `svn delete` on `items`.
fn schedule(
    svn: &SvnCli,
    root: &Path,
    command: &[&str],
    items: &[&Change],
) -> Result<(), CommitError> {
    let list = targets(root, items)?;
    let list = file(&list)?;
    let mut args: Vec<&OsStr> = command.iter().map(OsStr::new).collect();
    args.push(OsStr::new("--non-interactive"));
    args.push(OsStr::new("--targets"));
    let path = option(list.path())?;
    args.push(path.as_os_str());
    // Reading its output to the end keeps `svn` from waiting on a full pipe.
    svn.run_in(Some(root), args, &Cancel::default(), |out| {
        io::copy(out, &mut io::sink())
            .map(drop)
            .map_err(|e| SvnError::Io(e.to_string()))
    })?;
    Ok(())
}

/// Runs `svn commit` on `items`, and waits for it whatever happens. It runs again only
/// after the server refused to begin, for want of a sign-in or a trusted certificate.
fn send(
    svn: &SvnCli,
    root: &Path,
    items: &[&Change],
    message: &str,
    keep_locks: bool,
    progress: &dyn Fn(CommitProgress),
) -> Result<Committed, CommitError> {
    let total = items.len();
    let list = file(&targets(root, items)?)?;
    let message = file(message.replace("\r\n", "\n").trim_end().as_bytes())?;
    let (list_path, message_path) = (option(list.path())?, option(message.path())?);
    let [option, keeping] = lock::keeping(keep_locks);
    let args = [
        OsStr::new("commit"),
        option,
        keeping,
        OsStr::new("--non-interactive"),
        // Each item is named, so a folder never brings its unticked children.
        OsStr::new("--depth"),
        OsStr::new("empty"),
        OsStr::new("--encoding"),
        OsStr::new("UTF-8"),
        // The message is ours, even if the temporary folder is in a working copy.
        OsStr::new("--force-log"),
        OsStr::new("--file"),
        message_path.as_os_str(),
        OsStr::new("--targets"),
        list_path.as_os_str(),
    ];
    let never = Cancel::default();
    loop {
        let access = svn.access(Place::Copy(root), &never)?;
        let Running {
            mut child,
            stdout,
            errors,
            own: _own,
        } = svn.start(&access, Some(root), args)?;
        let mut output = Output::new(total);
        let mut stdout = BufReader::new(stdout);
        // The end of the output, or an error reading it, does not say how the commit
        // went. `wait` does.
        while let Ok(bytes) = stdout.fill_buf()
            && !bytes.is_empty()
        {
            let length = bytes.len();
            output.read(bytes, progress);
            stdout.consume(length);
        }
        drop(stdout);
        let success = child.wait().is_ok_and(|status| status.success());
        let errors = errors.join().unwrap_or_default();
        let has_begun = output.finishing;
        let failed = match output.finish(success, &errors) {
            Ok(done) => {
                svn.auth.accepted(&access);
                return Ok(done);
            }
            Err(failed) => failed,
        };
        let is_refused = matches!(
            failed.problem,
            CommitProblem::Authentication | CommitProblem::Certificate
        );
        if has_begun || !is_refused {
            return Err(failed);
        }
        progress(CommitProgress::Preparing);
        svn.settle(Place::Copy(root), access, failure(&errors), &never)?;
        // The user may have taken a while.
        check_unchanged(&svn.status(root, &never)?, items.iter().copied())?;
    }
}

/// `svn commit`'s output, read as it comes.
struct Output {
    total: usize,
    done: usize,
    files: usize,
    sending: bool,
    finishing: bool,
    line: Vec<u8>,
    revision: Option<u64>,
    /// The lines after the revision, where a failing hook is reported.
    after: Vec<u8>,
}

impl Output {
    fn new(total: usize) -> Output {
        Output {
            total,
            done: 0,
            files: 0,
            sending: false,
            finishing: false,
            line: Vec::new(),
            revision: None,
            after: Vec::new(),
        }
    }

    fn read(&mut self, bytes: &[u8], progress: &dyn Fn(CommitProgress)) {
        for &byte in bytes {
            if self.revision.is_some() {
                self.after.push(byte);
            } else if byte == b'\n' {
                self.end_line(progress);
            } else {
                self.line.push(byte);
                // One dot for each file, on a line that only ends after the last.
                if self.sending && byte == b'.' {
                    self.files += 1;
                    progress(CommitProgress::Files(self.files));
                } else if self.line == b"Transmitting file data " {
                    self.sending = true;
                }
            }
        }
    }

    fn end_line(&mut self, progress: &dyn Fn(CommitProgress)) {
        let line = std::mem::take(&mut self.line);
        self.sending = false;
        let starts = |words: &[&str]| words.iter().any(|w| line.starts_with(w.as_bytes()));
        if starts(&["Adding ", "Sending ", "Deleting ", "Replacing "]) {
            self.done += 1;
            progress(CommitProgress::Items {
                done: self.done.min(self.total),
                total: self.total,
            });
        } else if starts(&["Committing transaction"]) {
            self.finishing = true;
            progress(CommitProgress::Finishing);
        } else if let Some(rest) = line.strip_prefix(b"Committed revision ") {
            let digits: Vec<u8> = rest
                .iter()
                .copied()
                .take_while(u8::is_ascii_digit)
                .collect();
            self.revision = String::from_utf8(digits).ok().and_then(|d| d.parse().ok());
        }
    }

    fn finish(self, success: bool, errors: &str) -> Result<Committed, CommitError> {
        let clean: String = errors
            .lines()
            .map(|line| line.trim().trim_start_matches("svn: "))
            .filter(|line| !line.is_empty() && !line.contains("copies are always performed"))
            .collect::<Vec<_>>()
            .join("\n");
        // The revision was made, whatever happened to the working copy after.
        if success || self.revision.is_some() || clean.contains("Commit succeeded") {
            let after = names::decode(&self.after);
            let warning = [after.trim(), clean.as_str()]
                .into_iter()
                .filter(|text| !text.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(Committed {
                revision: self.revision,
                warning: (!warning.is_empty()).then_some(warning),
            });
        }
        let problem = match CommitProblem::of(&clean) {
            CommitProblem::Network | CommitProblem::Authentication | CommitProblem::Certificate
                if self.finishing =>
            {
                CommitProblem::Unknown
            }
            _ if clean.is_empty() => CommitProblem::Unknown,
            problem => problem,
        };
        Err(CommitError::new(problem, detail(problem, &clean)))
    }
}

/// The content of a `--targets` file for `svn` running in `root`: a path on each
/// line, with `./` in front, so a space at the start of a name counts, and an `@`
/// at the end, so one inside the name does.
///
/// The paths don't hold `root`. Its folders may have short names of their own
/// (`C:\Users\LONGNA~1`), which `svn` writes out for some items and not for others.
/// It then takes one working copy for two, and fails to lock it twice.
pub(super) fn targets(root: &Path, items: &[&Change]) -> Result<Vec<u8>, CommitError> {
    let mut list = Vec::new();
    for item in items {
        let line = names::readable_in(root, Path::new(&item.path))
            .and_then(|path| names::encode(path.to_str()?))
            .ok_or_else(|| CommitError::new(CommitProblem::Name, item.path.clone()))?;
        if item.path != "." {
            list.extend_from_slice(b"./");
        }
        list.extend_from_slice(&line);
        list.extend_from_slice(b"@\n");
    }
    Ok(list)
}

/// A temporary file only this user can read. It goes when it is dropped.
pub(super) fn file(content: &[u8]) -> io::Result<NamedTempFile> {
    let mut file = tempfile::Builder::new().prefix("ultra-svn-").tempfile()?;
    file.write_all(content)?;
    file.flush()?;
    Ok(file)
}

/// The path of a temporary file as an option's value, which takes no `@`.
pub(super) fn option(path: &Path) -> Result<std::path::PathBuf, CommitError> {
    names::readable(path)
        .ok_or_else(|| CommitError::new(CommitProblem::Name, path.display().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn read(chunks: &[&str]) -> (Output, Vec<CommitProgress>) {
        let seen = RefCell::new(Vec::new());
        let mut output = Output::new(2);
        for chunk in chunks {
            output.read(chunk.as_bytes(), &|p| seen.borrow_mut().push(p));
        }
        (output, seen.into_inner())
    }

    #[test]
    fn progress_follows_the_output() {
        let (output, seen) = read(&[
            "Adding         a.b.txt\r\nSen",
            "ding        b.txt\r\nTransmitting file data .",
            ".done\r\nCommitting transaction...\r\nCommitted revision 12.\r\n",
        ]);
        assert_eq!(
            seen,
            [
                CommitProgress::Items { done: 1, total: 2 },
                CommitProgress::Items { done: 2, total: 2 },
                CommitProgress::Files(1),
                CommitProgress::Files(2),
                CommitProgress::Finishing,
            ]
        );
        let done = output.finish(true, "").unwrap();
        assert_eq!((done.revision, done.warning), (Some(12), None));
    }

    #[test]
    fn a_hook_that_fails_after_the_commit_is_a_warning() {
        let (output, _) = read(&[
            "Committed revision 8.\n\nWarning: post-commit hook failed (exit code 1) with output:\nmail failed\n",
        ]);
        let done = output.finish(true, "").unwrap();
        assert_eq!(done.revision, Some(8));
        assert!(done.warning.unwrap().ends_with("mail failed"));
    }

    #[test]
    fn a_lost_connection_at_the_end_is_not_a_plain_failure() {
        let lost = "svn: E170013: Commit failed (details follow):\nsvn: E730054: Connection reset";
        let (output, _) = read(&["Sending        a\nCommitting transaction...\n"]);
        assert_eq!(
            output.finish(false, lost).unwrap_err().problem,
            CommitProblem::Unknown
        );
        let (output, _) = read(&["Sending        a\n"]);
        assert_eq!(
            output.finish(false, lost).unwrap_err().problem,
            CommitProblem::Network
        );
    }

    #[test]
    fn errors_are_recognized() {
        for (text, problem) in [
            (
                "E170001: Can't get username or password",
                CommitProblem::Authentication,
            ),
            (
                "E155011: File 'z' is out of date\nE160013: File not found",
                CommitProblem::OutOfDate,
            ),
            (
                "E195022: File 'h' is locked in another working copy",
                CommitProblem::FileLocked,
            ),
            (
                "E155004: Working copy 'wc' locked.",
                CommitProblem::WorkingCopyLocked,
            ),
            ("E200009: Something else", CommitProblem::Other),
        ] {
            let error = CommitError::from(SvnError::Failed(text.to_owned()));
            assert_eq!(error.problem, problem, "{text}");
        }
    }

    #[test]
    fn a_hook_rejection_shows_the_hooks_words() {
        let text = "E165001: Commit failed (details follow):\nE165001: Commit blocked by pre-commit hook (exit code 1) with output:\nTicket number missing";
        assert_eq!(detail(CommitProblem::Hook, text), "Ticket number missing");
    }
}
