//! The backend that runs the official `svn` client.

use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    sync::{Arc, Mutex, PoisonError},
    thread::{self, JoinHandle},
};

use super::{
    Ask, Cancel, Change, ChangeKind, Cleaned, CleanupError, CommitError, CommitProgress, Committed,
    Conflict, Diff, Ignored, Incoming, IncomingItem, Locked, LogPart, LogSource, Loose, Outcome,
    Recycled, Resolution, ResolveError, RevertError, Reverted, Revision, Rule, RuleChange, Seen,
    Status, SvnBackend, SvnError, Swap, Touched, TouchedItems, UpdateError, UpdateProgress,
    Updated, Version, WorkingCopy,
    auth::{Access, Auth},
    cleanup, commit, conflict, decode, ignore,
    lock::{self, Heard},
    log, names,
    old_texts::OldTexts,
    recycle, revert,
    stamp::Stamp,
    update, xml,
};

/// The oldest client Ultra SVN runs. How `svn` takes a password, and which certificate it
/// accepts, was tried with this one.
pub const MIN_VERSION: Version = Version(1, 15, 0);

/// Files over this size are not compared.
pub(super) const MAX_FILE: u64 = 8 * 1024 * 1024;

const PROGRAM: &str = if cfg!(windows) { "svn.exe" } else { "svn" };

/// Where a command gets what it asks for.
#[derive(Clone, Copy)]
pub(super) enum Place<'a> {
    /// The server of the working copy that this folder is in.
    Copy(&'a Path),
    /// The working copy, and its server only for what is not kept here.
    Here(&'a Path),
    /// The server of the repository with this URL.
    Repository(&'a str),
}

/// A started process, with its errors read on a thread of their own.
pub(super) struct Running {
    pub child: Child,
    pub stdout: ChildStdout,
    pub errors: JoinHandle<String>,
    /// To be dropped after the process ended.
    pub own: Own,
}

/// The processes of this app that run now.
type Processes = Arc<Mutex<Vec<u32>>>;

/// Counts a process as this app's own as long as it is there.
pub(super) struct Own(u32, Processes);

impl Drop for Own {
    fn drop(&mut self) {
        let mut all = self.1.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = all.iter().position(|id| *id == self.0) {
            all.swap_remove(at);
        }
    }
}

pub struct SvnCli {
    program: PathBuf,
    version: Version,
    old_texts: OldTexts,
    pub(super) auth: Auth,
    /// A working copy before and after an update that the server refused, or a cleanup:
    /// nothing else changed in it.
    pub(super) refused: Mutex<Option<(Stamp, Stamp)>>,
    processes: Processes,
}

impl SvnCli {
    /// Finds the newest client installed. `ULTRA_SVN` names one to use instead.
    pub fn discover() -> Result<SvnCli, SvnError> {
        if let Some(program) = env::var_os("ULTRA_SVN") {
            return SvnCli::at(PathBuf::from(program));
        }
        let mut too_old = None;
        let mut newest: Option<SvnCli> = None;
        for program in installed() {
            match SvnCli::at(program) {
                Ok(found) if newest.as_ref().is_none_or(|n| n.version < found.version) => {
                    newest = Some(found);
                }
                Err(error @ SvnError::ClientTooOld(_)) => too_old = Some(error),
                _ => {}
            }
        }
        newest.ok_or(too_old.unwrap_or(SvnError::ClientMissing))
    }

    /// Uses the client at `program`, refusing one older than [`MIN_VERSION`].
    pub fn at(program: PathBuf) -> Result<SvnCli, SvnError> {
        // It is started in other folders, where a relative path would be wrong.
        // A bare name is looked up on `PATH`.
        let program = match program.components().count() {
            1 => program,
            _ => std::path::absolute(&program).unwrap_or(program),
        };
        let mut client = SvnCli {
            program,
            version: MIN_VERSION,
            old_texts: OldTexts::default(),
            auth: Auth::default(),
            refused: Mutex::default(),
            processes: Processes::default(),
        };
        let text = client.run(["--version", "--quiet"], &Cancel::default(), |out| {
            let mut text = String::new();
            out.take(1024)
                .read_to_string(&mut text)
                .map_err(read_error)?;
            Ok(text)
        })?;
        client.version = Version::parse(&text).ok_or(SvnError::BadOutput(text))?;
        if client.version < MIN_VERSION {
            return Err(SvnError::ClientTooOld(client.version));
        }
        Ok(client)
    }

    /// Takes the user's Subversion settings and sign-ins from `settings`, if that is
    /// given, and has `ask` ask the user when a server wants something.
    pub fn with(mut self, settings: Option<PathBuf>, ask: Option<Arc<dyn Ask>>) -> SvnCli {
        self.auth = Auth::new(settings, ask);
        self
    }

    /// Starts `svn` with `args` and what `access` adds, in `folder` if there is one.
    pub(super) fn start(
        &self,
        access: &Access,
        folder: Option<&Path>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
    ) -> Result<Running, SvnError> {
        self.start_heard(access, folder, args, None)
    }

    /// [`SvnCli::start`], and `heard` follows what it writes to its errors.
    pub(super) fn start_heard(
        &self,
        access: &Access,
        folder: Option<&Path>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        heard: Option<Arc<Heard>>,
    ) -> Result<Running, SvnError> {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .args(access.args())
            // Messages in English, so errors can be recognized.
            .env("LC_ALL", "C")
            .env("LANGUAGE", "C")
            .stdin(match access.password() {
                Some(_) => Stdio::piped(),
                None => Stdio::null(),
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(folder) = folder {
            command.current_dir(folder);
        }
        hide_console(&mut command);
        let mut child = command.spawn().map_err(|e| SvnError::Io(e.to_string()))?;
        let own = Own(child.id(), self.processes.clone());
        self.processes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(child.id());
        let (Some(stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
            return Err(SvnError::Io("no output pipes".to_owned()));
        };
        if let (Some(password), Some(mut input)) = (access.password(), child.stdin.take()) {
            // It is far smaller than the pipe, so this never waits. A process that is gone
            // already says why itself.
            let _ = input.write_all(password.bytes());
        }
        // Read beside stdout, so neither pipe fills up and blocks the process.
        let errors = thread::spawn(move || {
            let mut text = Vec::new();
            if let Some(heard) = heard {
                let mut buffer = [0; 4096];
                while text.len() < 64 * 1024
                    && let Ok(read @ 1..) = stderr.read(&mut buffer)
                {
                    text.extend_from_slice(&buffer[..read]);
                    heard.errors(&text);
                }
            }
            let _ = stderr.by_ref().take(64 * 1024).read_to_end(&mut text);
            // The rest is read too: a full pipe would stop the process.
            let _ = io::copy(&mut stderr, &mut io::sink());
            names::decode(&text)
        });
        Ok(Running {
            child,
            stdout,
            errors,
            own,
        })
    }

    /// Whether the process `id` was started by this app and still runs.
    pub(super) fn is_own(&self, id: u32) -> bool {
        let all = self
            .processes
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.contains(&id)
    }

    /// Runs `svn` with `args` and gives its output to `read` as it arrives.
    fn run<T>(
        &self,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        cancel: &Cancel,
        read: impl FnOnce(&mut dyn Read) -> Result<T, SvnError>,
    ) -> Result<T, SvnError> {
        self.run_in(None, args, cancel, read)
    }

    /// [`SvnCli::run`] in `folder`.
    pub(super) fn run_in<T>(
        &self,
        folder: Option<&Path>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        cancel: &Cancel,
        read: impl FnOnce(&mut dyn Read) -> Result<T, SvnError>,
    ) -> Result<T, SvnError> {
        self.run_as(&self.auth.local(), folder, args, cancel, read)
    }

    /// Runs `svn` for something that `place` has. When the server refuses it, the user
    /// may sign in, and it runs again: `read` then begins again too.
    pub(super) fn ask<T>(
        &self,
        place: Place,
        folder: Option<&Path>,
        args: &[impl AsRef<OsStr>],
        cancel: &Cancel,
        mut read: impl FnMut(&mut dyn Read) -> Result<T, SvnError>,
    ) -> Result<T, SvnError> {
        let mut place = place;
        loop {
            let access = self.access(place, cancel)?;
            match self.run_as(&access, folder, args, cancel, &mut read) {
                Ok(done) => {
                    self.auth.accepted(&access);
                    return Ok(done);
                }
                Err(error) => match place {
                    // It has not used the sign-in that there may be.
                    Place::Here(root) if self.auth.has_any() && Auth::is_refusal(&error) => {
                        place = Place::Copy(root);
                    }
                    _ => self.settle(place, access, error, cancel)?,
                },
            }
        }
    }

    /// What a command that asks `place` goes with.
    pub(super) fn access(&self, place: Place, cancel: &Cancel) -> Result<Access, SvnError> {
        Ok(match place {
            // Without a sign-in there is nothing to look up.
            Place::Copy(root) if self.auth.has_any() => {
                self.auth.access(Some(self.repository(root, cancel)?))
            }
            Place::Copy(_) | Place::Here(_) => self.auth.access(None),
            Place::Repository(url) => self.auth.access(Some(url.to_owned())),
        })
    }

    /// A command with `access` ended with `error`. `Ok` is that it can run again.
    pub(super) fn settle(
        &self,
        place: Place,
        mut access: Access,
        error: SvnError,
        cancel: &Cancel,
    ) -> Result<(), SvnError> {
        if !Auth::is_refusal(&error) {
            return Err(error);
        }
        if let Place::Copy(root) | Place::Here(root) = place {
            access.set_repository(self.repository(root, cancel)?);
        }
        self.auth.settle(&access, error, cancel)
    }

    /// The URL of the repository that the working copy of `folder` is from.
    fn repository(&self, folder: &Path, cancel: &Cancel) -> Result<String, SvnError> {
        if let Some(known) = self.auth.repository(folder) {
            return Ok(known);
        }
        // Before it is read, so a change in between is seen.
        let stamp = Stamp::of(folder);
        let args = [
            "info",
            "--non-interactive",
            "--no-newline",
            "--show-item",
            "repos-root-url",
            ".",
        ];
        let url = self.run_in(Some(folder), args, cancel, read_limited)?;
        let url = names::decode(&url).trim().to_owned();
        self.auth.found_repository(folder, stamp, &url);
        Ok(url)
    }

    pub(super) fn run_as<T>(
        &self,
        access: &Access,
        folder: Option<&Path>,
        args: impl IntoIterator<Item = impl AsRef<OsStr>>,
        cancel: &Cancel,
        read: impl FnOnce(&mut dyn Read) -> Result<T, SvnError>,
    ) -> Result<T, SvnError> {
        if cancel.is_cancelled() {
            return Err(SvnError::Cancelled);
        }
        let Running {
            child,
            mut stdout,
            errors,
            own: _own,
        } = self.start(access, folder, args)?;
        let id = cancel.attach(child);

        let result = read(&mut stdout);
        drop(stdout);
        let mut child = cancel
            .detach(id)
            .ok_or_else(|| SvnError::Io("the process was lost".to_owned()))?;
        if result.is_err() {
            let _ = child.kill();
        }
        let status = child.wait().map_err(|e| SvnError::Io(e.to_string()))?;
        let errors = errors.join().unwrap_or_default();
        if cancel.is_cancelled() {
            return Err(SvnError::Cancelled);
        }
        match result {
            Err(SvnError::TooLarge) => Err(SvnError::TooLarge),
            // Subversion's own message says more than the cut-off output.
            _ if !status.success() && !errors.trim().is_empty() => Err(failure(&errors)),
            Ok(_) if !status.success() => Err(SvnError::Failed(format!("svn ended with {status}"))),
            result => result,
        }
    }

    /// The committed text of a file, as it was before the local change.
    pub(super) fn base(
        &self,
        root: &Path,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Vec<u8>, SvnError> {
        let file = root.join(path);
        let stamp = Stamp::of(&file).filter(Stamp::is_whole);
        if let Some(text) = stamp.as_ref().and_then(|s| self.old_texts.get(&file, s)) {
            return Ok(text.to_vec());
        }
        let args = [
            OsStr::new("cat"),
            OsStr::new("--non-interactive"),
            OsStr::new("--revision"),
            OsStr::new("BASE"),
            &target(root, path),
        ];
        // A working copy can be without these texts, and then `svn` asks the server.
        let text = self.ask(Place::Here(root), Some(root), &args, cancel, read_limited)?;
        if let Some(stamp) = stamp {
            self.old_texts.keep(file, stamp, &text);
        }
        Ok(text)
    }

    /// How the properties changed: here, or on the server up to `revision`.
    pub(super) fn properties(
        &self,
        root: &Path,
        path: &str,
        revision: Option<u64>,
        cancel: &Cancel,
    ) -> Result<Diff, SvnError> {
        let path = local(root, path);
        let range = revision.map_or("BASE".to_owned(), |to| format!("BASE:{to}"));
        let what = [
            OsStr::new("--revision"),
            OsStr::new(&range),
            // Unlike the other commands, `diff` takes a local path as it is.
            path.as_os_str(),
        ];
        let place = match revision {
            Some(_) => Place::Copy(root),
            None => Place::Here(root),
        };
        self.property_diff(place, Some(root), &what, cancel)
    }

    /// How the properties of one item differ between the two sides that `what` names.
    pub(super) fn property_diff(
        &self,
        place: Place,
        folder: Option<&Path>,
        what: &[&OsStr],
        cancel: &Cancel,
    ) -> Result<Diff, SvnError> {
        let args = [
            "diff",
            "--non-interactive",
            // Never the external diff program of the user's configuration.
            "--internal-diff",
            "--properties-only",
            "--depth",
            "empty",
        ];
        let args = args.iter().map(OsStr::new).chain(what.iter().copied());
        let args: Vec<&OsStr> = args.collect();
        let bytes = self.ask(place, folder, &args, cancel, read_limited)?;
        let text = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        // The changes come after a header of absolute paths and a ruler.
        let changes = text
            .split_once("\n____")
            .and_then(|(_, rest)| rest.split_once('\n'));
        Ok(Diff::Properties(
            changes
                .map_or(text.as_str(), |(_, changes)| changes)
                .to_owned(),
        ))
    }

    /// The diff of two texts that were read, or why there is none.
    pub(super) fn compare(
        kind: ChangeKind,
        old: Result<Vec<u8>, SvnError>,
        new: Result<Vec<u8>, SvnError>,
    ) -> Result<Diff, SvnError> {
        let (old, new) = match (old, new) {
            (Ok(old), Ok(new)) => (old, new),
            (Err(SvnError::TooLarge), _) | (_, Err(SvnError::TooLarge)) => {
                return Ok(Diff::Notice(SvnError::TooLarge.to_string()));
            }
            // E195007 / E200009: a folder has no text.
            (Err(SvnError::Failed(message)), _) | (_, Err(SvnError::Failed(message)))
                if message.contains("195007") =>
            {
                return Ok(Diff::Notice(format!("{} folder", kind.label())));
            }
            (Err(error), _) | (_, Err(error)) => return Err(error),
        };
        Ok(match (decode::text(old), decode::text(new)) {
            (Some(old), Some(new)) => Diff::Text { old, new },
            _ => Diff::Notice("Binary file".to_owned()),
        })
    }
}

impl SvnBackend for SvnCli {
    fn version(&self) -> Version {
        self.version
    }

    fn info(&self, path: &Path, cancel: &Cancel) -> Result<WorkingCopy, SvnError> {
        let no_copy = || SvnError::NotAWorkingCopy(path.to_path_buf());
        if !path.is_dir() {
            return Err(no_copy());
        }
        let args = ["info", "--xml", "--non-interactive", "."];
        self.run_in(Some(path), args, cancel, |out| {
            xml::info(BufReader::new(out), path)
        })
        .map_err(|error| match error {
            SvnError::Failed(message) if message.contains("155007") => no_copy(),
            error => error,
        })
    }

    fn look(&self, root: &Path, cancel: &Cancel) -> Result<Status, SvnError> {
        // In the folder, so the paths come back from there, however it is spelled.
        let args = ["status", "--xml", "--non-interactive", "."];
        let mut status = self.run_in(Some(root), args, cancel, |out| {
            xml::status(BufReader::with_capacity(64 * 1024, out), root)
        })?;
        conflict::mark_beside(&mut status.changes);
        Ok(status)
    }

    fn diff(&self, root: &Path, change: &Change, cancel: &Cancel) -> Result<Diff, SvnError> {
        let path = change.on_disk(root);
        if change.kind == ChangeKind::Properties {
            return self.properties(root, &change.path, None, cancel);
        }
        if path.is_dir() {
            return Ok(Diff::Notice(format!("{} folder", change.kind.label())));
        }
        let has_base = match change.kind {
            ChangeKind::Unversioned | ChangeKind::BesideConflict => false,
            ChangeKind::Added => change.copied,
            _ => true,
        };
        let old = if has_base {
            self.base(root, &change.path, cancel)
        } else {
            Ok(Vec::new())
        };
        let new = match change.kind {
            ChangeKind::Deleted | ChangeKind::Missing => Ok(Vec::new()),
            _ => read_file(&path),
        };
        SvnCli::compare(change.kind, old, new)
    }

    fn commit(
        &self,
        root: &Path,
        ticked: &[Change],
        message: &str,
        keep_locks: bool,
        progress: &dyn Fn(CommitProgress),
    ) -> Result<Committed, CommitError> {
        commit::commit(self, root, ticked, message, keep_locks, progress)
    }

    fn incoming(&self, root: &Path, cancel: &Cancel) -> Result<Incoming, UpdateError> {
        update::incoming(self, root, cancel)
    }

    fn merges(
        &self,
        root: &Path,
        incoming: &Incoming,
        cancel: &Cancel,
    ) -> Result<Vec<(String, bool)>, SvnError> {
        update::merges(self, root, incoming, cancel)
    }

    fn incoming_diff(
        &self,
        root: &Path,
        item: &IncomingItem,
        revision: u64,
        cancel: &Cancel,
    ) -> Result<Diff, SvnError> {
        update::diff(self, root, item, revision, cancel)
    }

    fn update(
        &self,
        root: &Path,
        folder: &str,
        incoming: &Incoming,
        cancel: &Cancel,
        progress: &dyn Fn(UpdateProgress),
    ) -> Result<Updated, UpdateError> {
        update::update(self, root, folder, incoming, cancel, progress)
    }

    fn log_source(
        &self,
        root: &Path,
        path: &str,
        cancel: &Cancel,
    ) -> Result<Option<LogSource>, UpdateError> {
        log::source(self, root, path, cancel)
    }

    fn log(
        &self,
        source: &LogSource,
        after: Option<u64>,
        limit: usize,
        cancel: &Cancel,
        found: &mut dyn FnMut(Revision),
    ) -> Result<LogPart, UpdateError> {
        log::log(self, source, after, limit, cancel, found)
    }

    fn touched(
        &self,
        source: &LogSource,
        revision: u64,
        cancel: &Cancel,
    ) -> Result<TouchedItems, UpdateError> {
        log::touched(self, source, revision, cancel)
    }

    fn touched_diff(
        &self,
        source: &LogSource,
        revision: u64,
        touched: &Touched,
        cancel: &Cancel,
    ) -> Result<Diff, SvnError> {
        log::diff(self, source, revision, touched, cancel)
    }

    fn conflict(&self, root: &Path, path: &str, cancel: &Cancel) -> Result<Conflict, SvnError> {
        conflict::read(self, root, path, cancel)
    }

    fn resolve(
        &self,
        root: &Path,
        path: &str,
        conflict: &Conflict,
        resolution: &Resolution,
        kept: &Path,
    ) -> Result<PathBuf, ResolveError> {
        conflict::resolve(self, root, path, conflict, resolution, kept)
    }

    fn revert(
        &self,
        root: &Path,
        path: &str,
        items: &[Change],
        seen: &Seen,
        kept: &Path,
    ) -> Result<Reverted, RevertError> {
        revert::revert(self, root, path, items, seen, kept)
    }

    fn revert_lines(
        &self,
        root: &Path,
        change: &Change,
        shown: (&str, &str),
        swaps: &[Swap],
        kept: &Path,
    ) -> Result<Reverted, RevertError> {
        revert::revert_lines(self, root, change, shown, swaps, kept)
    }

    fn sign_in(&self, root: &Path, cancel: &Cancel) -> Result<bool, SvnError> {
        let repository = self.repository(root, cancel)?;
        self.auth.sign_in_again(repository, cancel)
    }

    fn undo(&self, root: &Path, reverted: &Reverted) -> Result<(), RevertError> {
        revert::undo(self, root, reverted)
    }

    fn cleanup(&self, root: &Path, sure: bool, kept: &Path) -> Result<Cleaned, CleanupError> {
        cleanup::cleanup(self, root, sure, kept)
    }

    fn loose(&self, root: &Path, cancel: &Cancel) -> Result<Vec<Loose>, SvnError> {
        recycle::loose(self, root, cancel)
    }

    fn recycle(&self, root: &Path, items: &[Loose]) -> Result<Recycled, SvnError> {
        recycle::recycle(self, root, items)
    }

    fn ignored(&self, root: &Path, cancel: &Cancel) -> Result<Vec<Ignored>, SvnError> {
        ignore::ignored(self, root, cancel)
    }

    fn change_rule(
        &self,
        root: &Path,
        rule: &Rule,
        add: bool,
    ) -> Result<Option<RuleChange>, RevertError> {
        ignore::change(self, root, rule, add)
    }

    fn undo_rule(&self, root: &Path, change: &RuleChange) -> Result<(), RevertError> {
        ignore::undo(self, root, change)
    }

    fn needing_lock(&self, root: &Path, cancel: &Cancel) -> Result<Vec<String>, SvnError> {
        lock::needing(self, root, cancel)
    }

    fn lock(&self, root: &Path, paths: &[String], message: &str) -> Result<Outcome, UpdateError> {
        lock::lock(self, root, paths, message)
    }

    fn unlock(&self, root: &Path, paths: &[String]) -> Result<Outcome, UpdateError> {
        lock::unlock(self, root, paths)
    }

    fn take_over(
        &self,
        root: &Path,
        shown: &[Locked],
        message: &str,
    ) -> Result<Outcome, UpdateError> {
        lock::force(self, root, shown, Some(message))
    }

    fn break_locks(&self, root: &Path, shown: &[Locked]) -> Result<Outcome, UpdateError> {
        lock::force(self, root, shown, None)
    }
}

/// Where clients may be: the folders of `PATH`, then the usual installs.
/// Relative `PATH` entries are skipped, so a program in the current folder is
/// never run.
fn installed() -> Vec<PathBuf> {
    let mut found = Vec::new();
    let path = env::var_os("PATH").unwrap_or_default();
    let mut folders: Vec<PathBuf> = env::split_paths(&path)
        .filter(|p| p.is_absolute())
        .collect();
    if let Some(programs) = env::var_os("ProgramFiles").filter(|_| cfg!(windows)) {
        let programs = PathBuf::from(programs);
        folders.push(programs.join("TortoiseSVN").join("bin"));
        folders.push(programs.join("SlikSvn").join("bin"));
    }
    for folder in folders {
        let program = folder.join(PROGRAM);
        if program.is_file() && !found.contains(&program) {
            found.push(program);
        }
    }
    found
}

/// `path`, from `root`, for `svn` running there. The `./` keeps a name such as
/// `-r` from being read as an option.
pub(super) fn local(root: &Path, path: &str) -> PathBuf {
    let path = Path::new(path);
    let readable = names::readable_in(root, path);
    Path::new(".").join(readable.as_deref().unwrap_or(path))
}

/// [`local`] with an empty peg revision, the `@` at the end. Without it a name such
/// as `icon@2x.png` would be read as `icon` at revision `2x`.
pub(super) fn target(root: &Path, path: &str) -> OsString {
    let mut target = local(root, path).into_os_string();
    target.push("@");
    target
}

pub(super) fn failure(errors: &str) -> SvnError {
    let message = errors
        .lines()
        .map(|line| line.trim().trim_start_matches("svn: "))
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    SvnError::Failed(message)
}

fn read_error(error: io::Error) -> SvnError {
    SvnError::Io(error.to_string())
}

pub(super) fn read_limited(input: &mut dyn Read) -> Result<Vec<u8>, SvnError> {
    let mut bytes = Vec::new();
    input
        .take(MAX_FILE + 1)
        .read_to_end(&mut bytes)
        .map_err(read_error)?;
    if bytes.len() as u64 > MAX_FILE {
        Err(SvnError::TooLarge)
    } else {
        Ok(bytes)
    }
}

fn read_file(path: &Path) -> Result<Vec<u8>, SvnError> {
    let open = |error: io::Error| SvnError::Failed(format!("{}: {error}", path.display()));
    read_limited(&mut File::open(path).map_err(open)?)
}

#[cfg(windows)]
fn hide_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_console(_: &mut Command) {}
