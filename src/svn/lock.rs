//! Locks on files: who has them, and taking, releasing, taking over and breaking them.

use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{BufReader, Read},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use super::{
    Cancel, Change, ChangeKind, SvnCli, SvnError, UpdateError, auth, cleanup,
    cli::{Place, Running, failure, target},
    commit,
    xml::{self, Updates},
};

/// How many files go to one `svn`.
const AT_ONCE: usize = 100;

/// `svn lock` and `svn unlock` never end when an `svn://` server says that the user may
/// not do this. They are stopped when they said so and then nothing for this long.
const SILENCE: Duration = Duration::from_secs(4);

/// The property of a file that is read-only until it is locked.
const NEEDS_LOCK: &str = "svn:needs-lock";

/// A lock on a file, as the server or the working copy has it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lock {
    pub owner: String,
    pub comment: String,
    /// When it was made, as Subversion writes it.
    pub created: String,
    /// What tells it from every other lock.
    pub(super) token: String,
}

/// A file that is locked by this working copy, as far as it knows.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Held {
    pub path: String,
    pub lock: Lock,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// This working copy.
    Me,
    /// Nobody any more: the lock of this working copy was broken.
    Broken,
    /// Someone who took over the lock of this working copy, or got it after it was broken.
    TookOver,
    /// Someone else, or this user in another working copy.
    Other,
}

/// What the server says about the lock of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Locked {
    pub path: String,
    pub holder: Holder,
    /// The lock on the server. For a broken one, the one that was there.
    pub lock: Lock,
}

/// Why a file was not locked or unlocked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// This one has the lock.
    Locked(Lock),
    /// It is locked here already.
    Already,
    /// Someone committed a newer version.
    OutOfDate,
    /// The user may not lock it.
    Forbidden,
    /// Only files that are committed can be locked.
    Folder,
    NotCommitted,
    /// `svn` can't take this name.
    Name,
    /// The lock is not the one that was shown.
    Changed,
    /// In the server's words, such as those of a hook.
    Other(String),
}

/// How it went for each file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outcome {
    pub done: Vec<String>,
    pub refused: Vec<(String, Refusal)>,
}

/// What the server said about locks, for the files that have one here or there.
pub(super) fn locked(locks: Vec<(String, Option<Lock>, Option<Lock>)>) -> Vec<Locked> {
    let locks = locks.into_iter().filter_map(|(path, here, there)| {
        let (holder, lock) = match (here, there) {
            (Some(here), Some(there)) if here.token == there.token => (Holder::Me, there),
            (Some(_), Some(there)) => (Holder::TookOver, there),
            (Some(here), None) => (Holder::Broken, here),
            (None, Some(there)) => (Holder::Other, there),
            (None, None) => return None,
        };
        Some(Locked { path, holder, lock })
    });
    locks.collect()
}

/// The files with `svn:needs-lock`, sorted.
pub(super) fn needing(svn: &SvnCli, root: &Path, cancel: &Cancel) -> Result<Vec<String>, SvnError> {
    let found = found(svn, root, NEEDS_LOCK, cancel)?;
    let mut paths: Vec<String> = found.into_keys().collect();
    paths.sort();
    Ok(paths)
}

/// The value of the property `name` of each item that has it.
pub(super) fn found(
    svn: &SvnCli,
    root: &Path,
    name: &str,
    cancel: &Cancel,
) -> Result<HashMap<String, Vec<u8>>, SvnError> {
    let args = [
        "propget",
        "--recursive",
        "--xml",
        "--non-interactive",
        name,
        ".",
    ];
    let found = svn.run_in(Some(root), args, cancel, |out| {
        xml::properties(BufReader::with_capacity(64 * 1024, out), root)
    })?;
    let here = from_here(root);
    let found = found.into_iter().filter_map(|(path, mut values)| {
        let (_, value) = values.pop()?;
        Some((here(&path), value))
    });
    Ok(found.collect())
}

/// `svn propget` gives whole paths, spelled as they are on disk, whatever `root` is
/// spelled like. This makes them paths from `root`.
pub(super) fn from_here(root: &Path) -> impl Fn(&str) -> String {
    let real = std::fs::canonicalize(root).unwrap_or_default();
    let real = real.to_string_lossy().replace('\\', "/");
    let real = match real.strip_prefix("//?/UNC/") {
        Some(share) => format!("//{share}"),
        None => real.trim_start_matches("//?/").to_owned(),
    };
    let real = real.trim_end_matches('/').to_owned();
    move |path| {
        if real.is_empty() || !path.is_char_boundary(real.len().min(path.len())) {
            return path.to_owned();
        }
        let (start, rest) = path.split_at(real.len().min(path.len()));
        match rest.strip_prefix('/') {
            Some(rest) if start.eq_ignore_ascii_case(&real) => rest.to_owned(),
            None if rest.is_empty() && start.eq_ignore_ascii_case(&real) => ".".to_owned(),
            _ => path.to_owned(),
        }
    }
}

/// `paths` as changes, which is what a list of targets is made of.
fn changes(paths: &[String]) -> Vec<Change> {
    let change = |path: &String| Change {
        path: path.clone(),
        ..Change::default()
    };
    paths.iter().map(change).collect()
}

fn targets(root: &Path, args: &[&str], paths: &[String]) -> Vec<OsString> {
    let args = args.iter().map(OsString::from);
    args.chain(paths.iter().map(|path| target(root, path)))
        .collect()
}

/// What the server says about `paths`.
fn on_server(svn: &SvnCli, root: &Path, paths: &[String]) -> Result<Vec<Updates>, SvnError> {
    let args = [
        "status",
        "--show-updates",
        "--xml",
        "--non-interactive",
        "--depth",
        "empty",
    ];
    let never = Cancel::default();
    paths
        .chunks(AT_ONCE)
        .map(|paths| {
            let args = targets(root, &args, paths);
            svn.ask(Place::Copy(root), Some(root), &args, &never, |out| {
                xml::updates(BufReader::new(out), root)
            })
        })
        .collect()
}

/// Takes out of `paths` what can't be locked at all: one of them would make `svn` refuse
/// the others too.
fn sort_out(
    svn: &SvnCli,
    root: &Path,
    paths: &[String],
    outcome: &mut Outcome,
) -> Result<Vec<String>, SvnError> {
    let args = [
        "status",
        "--verbose",
        "--no-ignore",
        "--xml",
        "--non-interactive",
        "--depth",
        "empty",
    ];
    let mut good = Vec::new();
    for paths in paths.chunks(AT_ONCE) {
        let readable: Vec<String> = paths
            .iter()
            .filter(|path| commit::targets(root, &[&changes(&[(*path).clone()])[0]]).is_ok())
            .cloned()
            .collect();
        let args = targets(root, &args, &readable);
        let states = match readable.is_empty() {
            true => HashMap::new(),
            false => svn.run_in(Some(root), args, &Cancel::default(), |out| {
                xml::states(BufReader::new(out), root)
            })?,
        };
        for path in paths {
            let state = states.get(path).map(|(item, locked)| (&**item, *locked));
            let refusal = match state {
                _ if !readable.contains(path) => Refusal::Name,
                _ if root.join(path).is_dir() => Refusal::Folder,
                None | Some(("unversioned" | "ignored" | "added" | "none" | "external", _)) => {
                    Refusal::NotCommitted
                }
                Some((_, true)) => Refusal::Already,
                Some(_) => {
                    good.push(path.clone());
                    continue;
                }
            };
            outcome.refused.push((path.clone(), refusal));
        }
    }
    Ok(good)
}

pub(super) fn lock(
    svn: &SvnCli,
    root: &Path,
    paths: &[String],
    message: &str,
) -> Result<Outcome, UpdateError> {
    let mut outcome = Outcome::default();
    let paths = sort_out(svn, root, paths, &mut outcome)?;
    run(svn, root, &["lock"], &paths, Some(message), &mut outcome)?;
    Ok(outcome)
}

pub(super) fn unlock(svn: &SvnCli, root: &Path, paths: &[String]) -> Result<Outcome, UpdateError> {
    let mut outcome = Outcome::default();
    // One that is not locked here would make `svn` refuse the others too.
    let (paths, gone) = still_held(svn, root, paths)?;
    outcome.done = gone;
    run(svn, root, &["unlock"], &paths, None, &mut outcome)?;
    Ok(outcome)
}

/// Which of `paths` are locked here, and which are not.
fn still_held(
    svn: &SvnCli,
    root: &Path,
    paths: &[String],
) -> Result<(Vec<String>, Vec<String>), SvnError> {
    let args = ["status", "--xml", "--non-interactive", "--depth", "empty"];
    let mut held = HashSet::new();
    for paths in paths.chunks(AT_ONCE) {
        let args = targets(root, &args, paths);
        let status = svn.run_in(Some(root), args, &Cancel::default(), |out| {
            xml::status(BufReader::new(out), root)
        })?;
        held.extend(status.held.into_iter().map(|held| held.path));
    }
    Ok(paths.iter().cloned().partition(|path| held.contains(path)))
}

/// Takes the locks over, or breaks them when there is no `message`, unless they are no
/// longer the ones that were shown.
pub(super) fn force(
    svn: &SvnCli,
    root: &Path,
    shown: &[Locked],
    message: Option<&str>,
) -> Result<Outcome, UpdateError> {
    let mut outcome = Outcome::default();
    let paths: Vec<String> = shown.iter().map(|locked| locked.path.clone()).collect();
    let paths = match message {
        // A stale lock of this working copy is no reason not to get the real one.
        Some(_) => {
            let mut found = Outcome::default();
            let mut good = sort_out(svn, root, &paths, &mut found)?;
            for (path, refusal) in found.refused {
                match refusal {
                    Refusal::Already => good.push(path),
                    refusal => outcome.refused.push((path, refusal)),
                }
            }
            good
        }
        None => paths,
    };
    let now: HashMap<String, Lock> = on_server(svn, root, &paths)?
        .into_iter()
        .flat_map(|updates| updates.locks)
        .filter_map(|(path, _, there)| Some((path, there?)))
        .collect();
    let same = |path: &String| {
        let was = shown.iter().find(|locked| locked.path == *path);
        now.get(path).map(|lock| &lock.token) == was.map(|was| &was.lock.token)
    };
    let (paths, others): (Vec<String>, Vec<String>) = paths.into_iter().partition(same);
    let others = others.into_iter().map(|path| (path, Refusal::Changed));
    outcome.refused.extend(others);
    let command: &[&str] = match message {
        Some(_) => &["lock", "--force"],
        None => &["unlock", "--force"],
    };
    run(svn, root, command, &paths, message, &mut outcome)?;
    Ok(outcome)
}

/// Runs `command` on `paths`, a part of them at a time, and finds out how it went for each.
fn run(
    svn: &SvnCli,
    root: &Path,
    command: &[&str],
    paths: &[String],
    message: Option<&str>,
    outcome: &mut Outcome,
) -> Result<(), UpdateError> {
    let locks = command[0] == "lock";
    let io = |error: std::io::Error| SvnError::Io(error.to_string());
    let message = message
        .map(|message| message.replace("\r\n", "\n"))
        .filter(|message| !message.trim().is_empty());
    let message = match message {
        Some(message) => Some(commit::file(message.trim_end().as_bytes()).map_err(io)?),
        None => None,
    };
    for (at, paths) in paths.chunks(AT_ONCE).enumerate() {
        let list: Vec<Change> = changes(paths);
        let list = commit::targets(root, &list.iter().collect::<Vec<_>>())
            .map_err(|error| SvnError::Failed(error.to_string()))?;
        let list = commit::file(&list).map_err(io)?;
        let option = |path: &Path| -> Result<PathBuf, SvnError> {
            commit::option(path).map_err(|error| SvnError::Failed(error.to_string()))
        };
        let mut args: Vec<OsString> = command.iter().map(OsString::from).collect();
        args.push("--non-interactive".into());
        args.push("--targets".into());
        args.push(option(list.path())?.into());
        if let Some(message) = &message {
            args.extend(["--encoding", "UTF-8", "--force-log", "--file"].map(OsString::from));
            args.push(option(message.path())?.into());
        }
        let text = match watched(svn, root, &args) {
            Ok(()) => {
                outcome.done.extend(paths.iter().cloned());
                continue;
            }
            // Some of them were refused, and the others are done.
            Err(SvnError::Failed(text)) if text.contains("One or more locks could not") => text,
            // After a part is done, what is left is told file by file.
            Err(SvnError::Failed(text)) if at > 0 => text,
            Err(error) => return Err(error.into()),
        };
        let (held, free) = still_held(svn, root, paths)?;
        let (done, refused) = if locks { (held, free) } else { (free, held) };
        // Breaking someone's lock changes nothing here, so the server has to say.
        let (done, refused) = match command {
            ["unlock", "--force"] => (Vec::new(), paths.to_vec()),
            _ => (done, refused),
        };
        outcome.done.extend(done);
        explain(svn, root, refused, locks, &text, outcome)?;
    }
    Ok(())
}

/// Finds out why the server refused `paths`, of which it said `text`.
fn explain(
    svn: &SvnCli,
    root: &Path,
    paths: Vec<String>,
    locks: bool,
    text: &str,
    outcome: &mut Outcome,
) -> Result<(), SvnError> {
    let mut there: HashMap<String, Lock> = HashMap::new();
    let mut newer = HashSet::new();
    for updates in on_server(svn, root, &paths)? {
        let locks = updates.locks.into_iter();
        there.extend(locks.filter_map(|(path, _, there)| Some((path, there?))));
        newer.extend(updates.items.into_iter().map(|(change, _)| change.path));
    }
    let forbidden = [
        "E170001", "W170001", "E175013", "W175013", "E220004", "W220004",
    ]
    .iter()
    .any(|code| text.contains(code));
    let words = words(text);
    for path in paths {
        let refusal = match there.remove(&path) {
            Some(lock) if locks => Refusal::Locked(lock),
            // There is no lock left to release.
            None if !locks => {
                outcome.done.push(path);
                continue;
            }
            _ if newer.contains(&path) => Refusal::OutOfDate,
            _ if forbidden => Refusal::Forbidden,
            _ => Refusal::Other(words.clone()),
        };
        outcome.refused.push((path, refusal));
    }
    Ok(())
}

/// The part of `text` that says something: a hook's own words, or the first warning.
fn words(text: &str) -> String {
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.contains("One or more locks could not"))
        .collect();
    let hook = lines.iter().position(|line| line.ends_with("with output:"));
    let mut lines = match hook {
        Some(at) if at + 1 < lines.len() => {
            let said = lines[at + 1..].iter();
            said.take_while(|line| !line.starts_with("warning: "))
                .copied()
                .collect()
        }
        _ => lines,
    };
    lines.dedup();
    let first = lines.first().copied().unwrap_or_default();
    match first.strip_prefix("warning: ") {
        Some(warning) => warning
            .split_once(": ")
            .map_or(warning, |(_, rest)| rest)
            .to_owned(),
        None => lines.join("\n"),
    }
}

/// Runs `svn lock` or `svn unlock`, and ends it when it hangs after a refusal.
fn watched(svn: &SvnCli, root: &Path, args: &[OsString]) -> Result<(), SvnError> {
    let never = Cancel::default();
    loop {
        let access = svn.access(Place::Copy(root), &never)?;
        let heard = Arc::new(Heard::default());
        let Running {
            mut child,
            mut stdout,
            errors,
            own,
        } = svn.start_heard(&access, Some(root), args, Some(heard.clone()))?;
        let output = {
            let heard = heard.clone();
            thread::spawn(move || {
                let mut buffer = [0; 4096];
                while stdout.read(&mut buffer).is_ok_and(|read| read > 0) {
                    heard.something();
                }
            })
        };
        let io = |error: std::io::Error| SvnError::Io(error.to_string());
        let (status, hangs) = loop {
            if let Some(status) = child.try_wait().map_err(io)? {
                break (status, false);
            }
            if heard.is_refused() && heard.silent_for() > SILENCE {
                let _ = child.kill();
                break (child.wait().map_err(io)?, true);
            }
            thread::sleep(Duration::from_millis(15));
        };
        let _ = output.join();
        let errors = errors.join().unwrap_or_default();
        drop(own);
        if hangs {
            // Ended like this, it leaves the working copy locked.
            if let Err(error) = cleanup::after(svn, root, None) {
                log::warn!("could not clean up after svn: {error}");
            }
            return Err(SvnError::Failed("E170001: Authorization failed".to_owned()));
        }
        if status.success() {
            svn.auth.accepted(&access);
            return Ok(());
        }
        let error = match errors.trim().is_empty() {
            true => SvnError::Failed(format!("svn ended with {status}")),
            false => failure(&errors),
        };
        svn.settle(Place::Copy(root), access, error, &never)?;
    }
}

/// When a process last wrote something, and whether it was refused.
pub(super) struct Heard {
    start: Instant,
    /// In milliseconds after `start`.
    last: AtomicU64,
    refused: AtomicU64,
}

impl Default for Heard {
    fn default() -> Heard {
        Heard {
            start: Instant::now(),
            last: AtomicU64::new(0),
            refused: AtomicU64::new(0),
        }
    }
}

impl Heard {
    fn something(&self) {
        let now = self.start.elapsed().as_millis() as u64;
        self.last.store(now, Ordering::Release);
    }

    /// Takes in all that was written to the errors so far.
    pub fn errors(&self, text: &[u8]) {
        self.something();
        let text = String::from_utf8_lossy(text);
        if text.contains("W170001") && auth::is_forbidden(&text.replace("W170001", "E170001")) {
            self.refused.store(1, Ordering::Release);
        }
    }

    fn is_refused(&self) -> bool {
        self.refused.load(Ordering::Acquire) > 0
    }

    fn silent_for(&self) -> Duration {
        let last = Duration::from_millis(self.last.load(Ordering::Acquire));
        self.start.elapsed().saturating_sub(last)
    }
}

/// Whether a commit failed because `text` says that someone else has the lock of a file
/// that is in `held`.
pub(super) fn was_taken(text: &str, held: &[Held]) -> bool {
    text.split("lock on path '").skip(1).any(|rest| {
        let path = rest.split('\'').next().unwrap_or_default();
        held.iter().any(|held| {
            path.strip_suffix(&*held.path)
                .is_some_and(|before| before.is_empty() || before.ends_with('/'))
        })
    })
}

/// Whether a change of this kind can be of a file with a lock.
pub fn can_lock(change: &Change, root: &Path) -> bool {
    use ChangeKind::{Added, BesideConflict, Incomplete, Obstructed, Unversioned};
    let new = matches!(
        change.kind,
        Added | BesideConflict | Incomplete | Obstructed | Unversioned
    );
    !new && !change.on_disk(root).is_dir()
}

/// What makes `svn commit` keep the locks, or not, whatever the user's settings say.
pub(super) fn keeping(keep: bool) -> [&'static OsStr; 2] {
    [
        OsStr::new("--config-option"),
        OsStr::new(match keep {
            true => "config:miscellany:no-unlock=yes",
            false => "config:miscellany:no-unlock=no",
        }),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lock(token: &str) -> Option<Lock> {
        Some(Lock {
            token: token.to_owned(),
            ..Lock::default()
        })
    }

    #[test]
    fn whose_lock_it_is_shows_from_both_sides() {
        let found = locked(vec![
            ("mine".into(), lock("1"), lock("1")),
            ("taken".into(), lock("1"), lock("2")),
            ("broken".into(), lock("1"), None),
            ("other".into(), None, lock("2")),
        ]);
        let holders: Vec<_> = found.iter().map(|locked| locked.holder).collect();
        assert_eq!(
            holders,
            [Holder::Me, Holder::TookOver, Holder::Broken, Holder::Other]
        );
    }

    #[test]
    fn a_refusal_is_told_in_the_servers_words() {
        let hook = "warning: W165001: Lock blocked by pre-lock hook (exit code 1) with output:\nnot today\nwarning: W165001: Lock blocked by pre-lock hook (exit code 1) with output:\nnot today\nE200009: One or more locks could not be obtained";
        assert_eq!(words(hook), "not today");
        let plain = "warning: W160035: Path '/a.txt' is locked\nE200009: One or more locks could not be obtained";
        assert_eq!(words(plain), "Path '/a.txt' is locked");
    }

    #[test]
    fn a_taken_lock_is_known_from_the_error() {
        let text = "E160039: User 'ana' does not own lock on path '/trunk/a.txt' (currently locked by 'ben')";
        let held = |path: &str| {
            [Held {
                path: path.to_owned(),
                ..Held::default()
            }]
        };
        assert!(was_taken(text, &held("a.txt")));
        assert!(was_taken(text, &held("trunk/a.txt")));
        assert!(!was_taken(text, &held("ba.txt")) && !was_taken(text, &held(".txt")));
    }

    #[test]
    fn whole_paths_become_paths_from_the_folder() {
        let folder = tempfile::tempdir().unwrap();
        let here = from_here(folder.path());
        let real = std::fs::canonicalize(folder.path()).unwrap();
        let real = real.to_string_lossy().replace('\\', "/");
        let real = real.trim_start_matches("//?/");
        assert_eq!(here(&format!("{real}/a/é.txt")), "a/é.txt");
        assert_eq!(here(real), ".");
        assert_eq!(here("a/b.txt"), "a/b.txt");
    }
}
