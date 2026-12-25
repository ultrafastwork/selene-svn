//! Taking changes back, and bringing them back again.
//!
//! `svn revert` deletes copied and moved items with everything in them, overwrites
//! whatever is in the place of a deleted or missing file, and finishes a revert that
//! failed at the next cleanup. So everything it could touch is checked and copied first.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs,
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, BufReader, Read},
    ops::Range,
    path::{Path, PathBuf},
    time::SystemTime,
};

use super::{
    Cancel, Change, ChangeKind, SvnCli, SvnError, cleanup,
    cli::{local, read_limited, target},
    commit, decode,
    files::{self, New, Sum, free, put, sum},
    names,
    plan::{find, is_in},
    xml::{self, About, Properties},
};

/// How many paths go on one command line.
const AT_ONCE: usize = 100;

/// A file as it was when it was shown: its size and when it was written. `None` when
/// there was none.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seen(Option<(u64, SystemTime)>);

impl Seen {
    /// Take it before reading the file: a change in between then shows as one.
    pub fn of(path: &Path) -> Seen {
        let about = fs::metadata(path).ok().filter(fs::Metadata::is_file);
        Seen(about.and_then(|about| Some((about.len(), about.modified().ok()?))))
    }
}

/// Lines of the new text that make way for lines of the old one. Either may be empty.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Swap {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

/// What was taken back, and what it takes to undo that.
#[derive(Debug, Clone)]
pub struct Reverted {
    /// The folder with the versions from before.
    pub kept: PathBuf,
    how: How,
}

#[derive(Debug, Clone)]
enum How {
    Lines { file: Kept, after: Sum },
    Items(Items),
}

#[derive(Debug, Clone)]
struct Items {
    /// The changes, sorted by path.
    before: Vec<Step>,
    files: Vec<Kept>,
    /// The status and the files as the revert left them.
    after: Vec<Change>,
    digest: u64,
    /// The copied and moved items that were still on disk then. Subversion deletes
    /// them, but not in an added folder.
    left: Vec<String>,
}

/// One change, with what its status doesn't say.
#[derive(Debug, Clone)]
struct Step {
    change: Change,
    about: About,
    properties: Option<Properties>,
    /// The versioned items in a deleted or missing folder, and itself.
    versioned: Vec<String>,
}

/// A file that was copied to the kept folder.
#[derive(Debug, Clone)]
struct Kept {
    /// Its path from the root, spelled as it was on disk.
    path: String,
    copy: PathBuf,
    read_only: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RevertProblem {
    Changed,
    InUse,
    NotKept,
    NotWritten,
    /// Ultra SVN can't take this back safely. The detail says why.
    Unsupported,
    Failed,
    /// An interrupted operation left the working copy locked.
    WorkingCopyLocked,
    Partly,
    /// The file changed after the revert.
    ChangedAfter,
    UndoInUse,
    NotUndone,
    /// An ignore rule couldn't be written.
    RuleFailed,
    /// The ignore rules changed after that.
    RuleChangedAfter,
}

impl RevertProblem {
    /// What happened to `name`, and what to do about it.
    pub fn explanation(self, name: &str) -> (String, &'static str) {
        let show = "Your version from before is kept. Copy what you need from it.";
        match self {
            RevertProblem::Changed => (
                format!("{name} changed since it was shown here, so nothing was reverted."),
                "Look at it again, then try once more.",
            ),
            RevertProblem::InUse => (
                format!("Another program is using {name}, so nothing was reverted."),
                "Close it there, then try again.",
            ),
            RevertProblem::NotKept => (
                format!("Ultra SVN couldn't keep a copy of {name}, so nothing was reverted."),
                "",
            ),
            RevertProblem::NotWritten => (
                format!("{name} couldn't be written, so nothing was reverted."),
                "",
            ),
            RevertProblem::Unsupported => (
                format!("Ultra SVN can't revert {name} safely, so nothing changed."),
                "",
            ),
            RevertProblem::Failed => (format!("Subversion couldn't revert {name}."), ""),
            RevertProblem::WorkingCopyLocked => (
                "The working copy is locked, so nothing changed.".to_owned(),
                "An earlier operation was interrupted, or another Subversion program is at work.",
            ),
            RevertProblem::RuleFailed => (
                format!("Subversion couldn't change the ignore rules of {name}."),
                "",
            ),
            RevertProblem::RuleChangedAfter => (
                format!("The ignore rules of {name} changed after that, so nothing was written."),
                "Change them with \"Ignored files\", or revert the folder's properties.",
            ),
            RevertProblem::Partly => (
                format!("Only a part of {name} was reverted."),
                "The versions from before are kept.",
            ),
            RevertProblem::ChangedAfter => (
                format!("{name} changed after the revert, so nothing was written."),
                show,
            ),
            RevertProblem::UndoInUse => (
                format!("Another program is using {name}, so nothing was written."),
                "Close it there, then try again.",
            ),
            RevertProblem::NotUndone => (format!("Not all of {name} could be brought back."), show),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RevertError {
    pub problem: RevertProblem,
    /// Subversion's or Windows' own words, or the reason.
    pub detail: String,
    /// The folder with the versions from before, if something was done.
    pub kept: Option<PathBuf>,
}

impl RevertError {
    pub fn new(problem: RevertProblem, detail: impl ToString) -> RevertError {
        RevertError {
            problem,
            detail: detail.to_string(),
            kept: None,
        }
    }

    fn unsupported(reason: impl ToString) -> RevertError {
        RevertError::new(RevertProblem::Unsupported, reason)
    }
}

impl From<SvnError> for RevertError {
    fn from(error: SvnError) -> RevertError {
        let problem = match &error {
            SvnError::Failed(text) if cleanup::is_locked(text) => RevertProblem::WorkingCopyLocked,
            _ => RevertProblem::Failed,
        };
        RevertError::new(problem, error)
    }
}

/// Whether reverting a change of this kind takes everything in the folder along.
fn takes_all(kind: ChangeKind) -> bool {
    use ChangeKind::{Added, Deleted, Missing, Replaced};
    matches!(kind, Added | Deleted | Missing | Replaced)
}

/// The positions of the changes that are reverted with the one at `path`: what is in the
/// folder, the other half of each move, and the deleted folder around it. `changes` are
/// sorted by path.
pub fn covered(changes: &[Change], path: &str) -> Vec<usize> {
    let mut found = HashSet::new();
    let mut waiting = vec![path];
    while let Some(path) = waiting.pop() {
        // What is in a deleted folder can't come back without it.
        let gone = path
            .match_indices('/')
            .filter_map(|(end, _)| find(changes, &path[..end]))
            .find(|at| matches!(changes[*at].kind, ChangeKind::Deleted | ChangeKind::Missing));
        let Some(top) = gone.or_else(|| find(changes, path)) else {
            continue;
        };
        let inside: Vec<usize> = if takes_all(changes[top].kind) {
            (top..changes.len())
                .filter(|at| is_in(&changes[*at].path, &changes[top].path))
                .collect()
        } else {
            vec![top]
        };
        for at in inside {
            let change = &changes[at];
            let stays = matches!(
                change.kind,
                ChangeKind::Unversioned | ChangeKind::BesideConflict
            );
            if !stays && found.insert(at) {
                let halves = [&change.moved_from, &change.moved_to];
                waiting.extend(halves.into_iter().flatten().map(|path| &**path));
            }
        }
    }
    let mut found: Vec<usize> = found.into_iter().collect();
    found.sort_unstable();
    found
}

/// The changes that are not in a folder for which `takes` holds.
fn outside(items: &[Change], takes: fn(&Change) -> bool) -> Vec<&Change> {
    let folders: HashSet<&str> = items
        .iter()
        .filter(|c| takes(c))
        .map(|c| c.path.as_str())
        .collect();
    let inside = |path: &str| {
        path.match_indices('/')
            .any(|(end, _)| folders.contains(&path[..end]))
    };
    items.iter().filter(|c| !inside(&c.path)).collect()
}

/// The changes that are not in another one of them.
fn tops(items: &[Change]) -> Vec<&Change> {
    outside(items, |c| takes_all(c.kind))
}

/// Whether a revert leaves this on disk. That is so for what was added, unless it is in
/// a copied folder: Subversion deletes that one with all that is in it.
fn stays(change: &Change) -> bool {
    change.kind == ChangeKind::Added && !change.copied
}

/// Runs `svn` on `paths`, a part of them at a time, and gives each output to `read`.
fn ask(
    svn: &SvnCli,
    root: &Path,
    args: &[&str],
    paths: &[&str],
    mut read: impl FnMut(&mut dyn Read) -> Result<(), SvnError>,
) -> Result<(), SvnError> {
    for part in paths.chunks(AT_ONCE) {
        let args = args.iter().map(OsString::from);
        let args = args.chain(part.iter().map(|path| target(root, path)));
        svn.run_in(Some(root), args, &Cancel::default(), &mut read)?;
    }
    Ok(())
}

/// Runs `svn` for what it does, and not for what it says.
fn run(
    svn: &SvnCli,
    root: &Path,
    args: impl IntoIterator<Item = OsString>,
) -> Result<(), SvnError> {
    svn.run_in(Some(root), args, &Cancel::default(), |out| {
        io::copy(out, &mut io::sink())
            .map(drop)
            .map_err(|e| SvnError::Io(e.to_string()))
    })
}

fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// What the status says now about `items`, and what is in those that are folders.
fn status(svn: &SvnCli, root: &Path, items: &[Change]) -> Result<Vec<Change>, SvnError> {
    let tops = tops(items);
    let whole = tops.iter().any(|c| takes_all(c.kind));
    let depth = if whole { "infinity" } else { "empty" };
    let args = ["status", "--xml", "--non-interactive", "--depth", depth];
    let paths: Vec<&str> = tops.iter().map(|c| c.path.as_str()).collect();
    let mut found = Vec::new();
    ask(svn, root, &args, &paths, |out| {
        found.extend(xml::status(BufReader::new(out), root)?.changes);
        Ok(())
    })?;
    found.sort_by(|a, b| a.path.cmp(&b.path));
    // Two targets can name one item, when their names differ only in case.
    found.dedup();
    Ok(found)
}

/// The files in `folder`, or `folder` itself when it is one, sorted.
pub(super) fn walk(folder: &Path, found: &mut Vec<PathBuf>) -> io::Result<()> {
    if folder.is_file() {
        found.push(folder.to_path_buf());
        return Ok(());
    }
    if !folder.is_dir() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(folder)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(fs::DirEntry::file_name);
    for entry in entries {
        let kind = entry.file_type()?;
        if kind.is_dir() {
            walk(&entry.path(), found)?;
        } else if kind.is_file() {
            found.push(entry.path());
        }
    }
    Ok(())
}

/// Every file a revert of `items` changes or has changed. The files of a plain addition
/// are left out: they stay as they are, whatever happens to them.
fn touched(root: &Path, items: &[Change]) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    for change in outside(items, |c| takes_all(c.kind) && !stays(c)) {
        if !stays(change) {
            walk(&change.on_disk(root), &mut found)?;
        }
    }
    Ok(found)
}

/// Which of the copied and moved `items` are on disk.
fn copies_on_disk<'a>(root: &Path, items: impl Iterator<Item = &'a Change>) -> Vec<String> {
    items
        .filter(|c| c.copied && !only_case(c) && c.on_disk(root).exists())
        .map(|c| c.path.clone())
        .collect()
}

fn changes(steps: &[Step]) -> impl Iterator<Item = &Change> {
    steps.iter().map(|step| &step.change)
}

/// Whether this was renamed in upper and lower case only. Its two names are one on disk.
fn only_case(change: &Change) -> bool {
    let from = change.moved_from.as_deref();
    from.is_some_and(|from| from.to_lowercase() == change.path.to_lowercase())
}

fn digest(files: &[PathBuf]) -> io::Result<u64> {
    let mut hasher = DefaultHasher::new();
    for file in files {
        (file, sum(file)?).hash(&mut hasher);
    }
    Ok(hasher.finish())
}

/// Reads the properties of what in `items` has some of its own.
fn properties(
    svn: &SvnCli,
    root: &Path,
    items: &[Change],
) -> Result<HashMap<String, Properties>, SvnError> {
    let own: Vec<Change> = items.iter().filter(|c| has_own(c)).cloned().collect();
    let whole = own.iter().any(|c| takes_all(c.kind));
    let depth = if whole { "infinity" } else { "empty" };
    let args = [
        "proplist",
        "--verbose",
        "--xml",
        "--non-interactive",
        "--depth",
        depth,
    ];
    let paths: Vec<&str> = tops(&own).iter().map(|c| c.path.as_str()).collect();
    let mut found = HashMap::new();
    ask(svn, root, &args, &paths, |out| {
        found.extend(xml::properties(BufReader::new(out), root)?);
        Ok(())
    })?;
    Ok(found)
}

fn has_own(change: &Change) -> bool {
    use ChangeKind::{Added, Properties, Replaced};
    change.properties || matches!(change.kind, Added | Properties | Replaced)
}

/// `svn` gives its own properties in the Windows code page, with a `?` for what isn't
/// in it. The diff has the real text.
fn check_exact(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    properties: &Properties,
) -> Result<(), RevertError> {
    let doubtful =
        |(name, value): &&(String, Vec<u8>)| name.starts_with("svn:") && value.contains(&b'?');
    for (name, value) in properties.iter().filter(doubtful) {
        let diff = match svn.properties(root, path, None, &Cancel::default())? {
            super::Diff::Properties(diff) => diff,
            _ => String::new(),
        };
        let shown: HashSet<&str> = diff
            .lines()
            .filter_map(|line| line.strip_prefix(['+', ' ']))
            .collect();
        let changed = diff
            .lines()
            .any(|line| line.split_once(": ").is_some_and(|(_, of)| of == name));
        let value = names::decode(value);
        if changed && value.lines().any(|l| l.contains('?') && !shown.contains(l)) {
            return Err(RevertError::unsupported(format!(
                "{path}: the property {name} has characters outside your Windows language settings, so Undo couldn't bring it back."
            )));
        }
    }
    Ok(())
}

/// A value as `svn propset` reads it with `--encoding UTF-8`.
fn as_written(name: &str, value: &[u8]) -> Vec<u8> {
    if name.starts_with("svn:") {
        names::decode(value).replace("\r\n", "\n").into_bytes()
    } else {
        value.to_vec()
    }
}

/// `path` on disk from `root`, with the last name spelled as it is there.
fn spelled(root: &Path, path: &str) -> String {
    let real = fs::canonicalize(root.join(path)).ok();
    let name = real.as_deref().and_then(Path::file_name);
    let name = name.map(|name| name.to_string_lossy().into_owned());
    match (name, path.rsplit_once('/')) {
        (Some(name), Some((folder, _))) => format!("{folder}/{name}"),
        (Some(name), None) => name,
        (None, _) => path.to_owned(),
    }
}

fn from_root(root: &Path, file: &Path) -> String {
    let path = file.strip_prefix(root).unwrap_or(file);
    path.to_string_lossy().replace('\\', "/")
}

/// Refuses what can't be brought back exactly, and finds out the rest of what Undo needs.
fn prepare(svn: &SvnCli, root: &Path, items: &[Change]) -> Result<Vec<Step>, RevertError> {
    let unsupported = RevertError::unsupported;
    if let Some(change) = items.iter().find(|c| !c.kind.can_revert()) {
        return Err(unsupported(format!(
            "{} is \"{}\". Solve that first.",
            change.path,
            change.kind.label()
        )));
    }
    let far = |change: &Change| {
        let paths = [Some(&*change.path), change.moved_from.as_deref()];
        change.copied
            && paths
                .into_iter()
                .flatten()
                .any(|p| names::encode(p).is_none())
    };
    if let Some(change) = items.iter().find(|c| far(c)) {
        return Err(unsupported(format!(
            "svn can't read the name {} with your Windows language settings.",
            change.path
        )));
    }
    commit::targets(root, &tops(items)).map_err(|error| {
        unsupported(format!(
            "svn can't read the name {} with your Windows language settings.",
            error.detail
        ))
    })?;

    use ChangeKind::{Added, Deleted, Missing, Replaced};
    let asked: Vec<&str> = items
        .iter()
        .filter(|c| c.copied || matches!(c.kind, Deleted | Missing | Replaced | Added))
        .map(|c| c.path.as_str())
        .collect();
    let mut about = HashMap::new();
    let args = ["info", "--xml", "--non-interactive"];
    ask(svn, root, &args, &asked, |out| {
        about.extend(xml::about(BufReader::new(out), root)?);
        Ok(())
    })?;
    let mut properties = properties(svn, root, items)?;

    let mut steps = Vec::with_capacity(items.len());
    for change in items {
        let about = about.remove(&change.path).unwrap_or_default();
        let place = change.on_disk(root);
        let path = &change.path;
        match change.kind {
            Replaced if about.folder || place.is_dir() => {
                return Err(unsupported(format!("{path} is a replaced folder.")));
            }
            Replaced if change.moved_from.is_some() => {
                return Err(unsupported(format!(
                    "{path} was replaced by another item that was moved."
                )));
            }
            Deleted | Missing if place.is_dir() != about.folder && place.exists() => {
                return Err(unsupported(format!(
                    "Something of another kind is in the place of {path}. Move it away first."
                )));
            }
            Deleted if about.folder && change.moved_to.is_some() && place.exists() => {
                return Err(unsupported(format!(
                    "There is a new folder in the place of {path}. Move it away first."
                )));
            }
            _ => {}
        }
        if change.copied && about.folder && place.is_dir() {
            // Subversion deletes a copied folder with all that is in it.
            let args = ["status", "--xml", "--non-interactive", "--no-ignore"];
            let mut loose = Vec::new();
            ask(svn, root, &args, &[path], |out| {
                let strange = |item: &str| {
                    matches!(item, "unversioned" | "ignored" | "external" | "obstructed")
                };
                loose = xml::paths(BufReader::new(out), root, strange)?;
                Ok(())
            })?;
            if let Some(first) = loose.first() {
                return Err(unsupported(format!(
                    "Subversion would delete {first} with the folder {path}, although it isn't versioned. Move it out first."
                )));
            }
        }
        let mut versioned = Vec::new();
        if matches!(change.kind, Deleted | Missing) && change.moved_to.is_none() {
            versioned.push(path.clone());
            if about.folder {
                let args = ["status", "--xml", "--non-interactive", "--verbose"];
                ask(svn, root, &args, &[path], |out| {
                    let known = |item: &str| {
                        !matches!(item, "unversioned" | "ignored" | "external" | "none")
                    };
                    versioned = xml::paths(BufReader::new(out), root, known)?;
                    Ok(())
                })?;
            }
        }
        let own = has_own(change).then(|| properties.remove(path).unwrap_or_default());
        if let Some(own) = &own {
            check_exact(svn, root, path, own)?;
        }
        steps.push(Step {
            change: change.clone(),
            about,
            properties: own,
            versioned,
        });
    }
    Ok(steps)
}

/// The files that a revert overwrites or deletes and that can't be had again.
fn threatened(root: &Path, steps: &[Step]) -> io::Result<Vec<String>> {
    let mut found = Vec::new();
    let copied: HashSet<&str> = steps
        .iter()
        .filter(|step| step.change.copied)
        .map(|step| step.change.path.as_str())
        .collect();
    for step in steps {
        let change = &step.change;
        let place = change.on_disk(root);
        if place.is_file() {
            let mut folders = change.path.match_indices('/');
            let stays =
                stays(change) && !folders.any(|(end, _)| copied.contains(&change.path[..end]));
            if !stays && change.kind != ChangeKind::Properties {
                found.push(spelled(root, &change.path));
            }
        } else if step.about.folder && !step.versioned.is_empty() && place.is_dir() {
            let known: HashSet<String> = step.versioned.iter().map(|p| p.to_lowercase()).collect();
            let mut files = Vec::new();
            walk(&place, &mut files)?;
            let files = files.iter().map(|file| from_root(root, file));
            found.extend(files.filter(|path| known.contains(&path.to_lowercase())));
        }
    }
    found.sort();
    found.dedup();
    Ok(found)
}

/// Copies `paths` to `folder`, and checks that the copies are whole.
fn keep(root: &Path, folder: &Path, paths: &[String]) -> io::Result<Vec<Kept>> {
    let mut kept = Vec::new();
    for path in paths {
        let (file, copy) = (root.join(path), folder.join(path));
        let read_only = fs::metadata(&file)?.permissions().readonly();
        files::copy(&file, &copy)?;
        kept.push(Kept {
            path: path.clone(),
            copy,
            read_only,
        });
    }
    // Only now: copying many files takes a while.
    for Kept { path, copy, .. } in &kept {
        if sum(&root.join(path))? != sum(copy)? {
            return Err(io::Error::other(format!("{path} changed meanwhile.")));
        }
    }
    Ok(kept)
}

/// Writes down what a copy of the files doesn't show.
fn describe(folder: &Path, steps: &[Step]) -> io::Result<()> {
    let plain = |s: &Step| s.change.kind == ChangeKind::Modified && !s.change.properties;
    if steps.iter().all(plain) {
        return Ok(());
    }
    let mut text = String::from("Ultra SVN reverted these changes.\n");
    for Step {
        change,
        about,
        properties,
        ..
    } in steps
    {
        text += &format!("\n{}: {}\n", change.kind.label(), change.path);
        if let Some(from) = &change.moved_from {
            text += &format!("  Moved from {from}\n");
        } else if let Some((url, revision)) = &about.copied_from {
            text += &format!("  Copied from {url}, revision {revision}\n");
        }
        for (name, value) in properties.iter().flatten() {
            text += &format!("  Property {name}:\n");
            for line in names::decode(value).lines() {
                text += &format!("    {line}\n");
            }
        }
    }
    fs::write(folder.join("About this revert.txt"), text)
}

fn clean_up(svn: &SvnCli, root: &Path, error: &RevertError) {
    // It may have left the working copy locked, with its last steps in a list.
    if let Err(error) = cleanup::after(svn, root, Some(&error.detail)) {
        log::warn!("could not clean up: {error}");
    }
}

pub(super) fn revert(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    items: &[Change],
    seen: &Seen,
    kept: &Path,
) -> Result<Reverted, RevertError> {
    use RevertProblem::{Changed, InUse, NotKept, Partly};
    let versioned = |changes: &[Change]| -> Vec<Change> {
        let loose = [ChangeKind::Unversioned, ChangeKind::BesideConflict];
        let changes = changes.iter().filter(|c| !loose.contains(&c.kind));
        changes.cloned().collect()
    };
    let Some(picked) = items.iter().find(|c| c.path == path) else {
        return Err(RevertError::new(Changed, ""));
    };
    let now = status(svn, root, items)?;
    if versioned(&now) != items || Seen::of(&picked.on_disk(root)) != *seen {
        return Err(RevertError::new(Changed, ""));
    }
    let steps = prepare(svn, root, items)?;
    let at_risk = threatened(root, &steps).map_err(|e| RevertError::new(NotKept, e))?;
    let touched_now = touched(root, items).map_err(|e| RevertError::new(InUse, e))?;
    for file in &touched_now {
        free(file).map_err(|e| RevertError::new(InUse, e))?;
    }

    let name = match path {
        "." => root.file_name().unwrap_or_default().to_string_lossy(),
        _ => picked.file_name().into(),
    };
    let folder = files::new_kept(kept, &name).map_err(|e| RevertError::new(NotKept, e))?;
    let nothing_done = |error: RevertError| {
        let _ = fs::remove_dir_all(&folder);
        error
    };
    let copies = keep(root, &folder, &at_risk)
        .and_then(|copies| describe(&folder, &steps).map(|()| copies))
        .map_err(|e| nothing_done(RevertError::new(NotKept, e)))?;
    // Copying may have taken a while.
    if Seen::of(&picked.on_disk(root)) != *seen {
        return Err(nothing_done(RevertError::new(Changed, "")));
    }

    let digest_before = digest(&touched_now).ok();
    let result = svn_revert(svn, root, items);
    if let Err(error) = &result {
        clean_up(svn, root, error);
    }
    // From here on something may be gone, so an error has to say where the copies are.
    let partly = |detail: String| RevertError {
        kept: Some(folder.clone()),
        ..RevertError::new(Partly, detail)
    };
    let look = || status(svn, root, items).map_err(|e| partly(e.to_string()));
    let mut after = look()?;
    if result.is_ok() && !versioned(&after).is_empty() {
        // Of a file that was renamed only in upper and lower case, one half is now
        // missing: Subversion deleted it as the other one.
        svn_revert(svn, root, items).map_err(|e| partly(e.detail))?;
        after = look()?;
    }
    let left = touched(root, items).and_then(|files| digest(&files));
    let mut done = Reverted {
        kept: folder.clone(),
        how: How::Items(Items {
            before: steps,
            files: copies,
            after: Vec::new(),
            digest: 0,
            left: Vec::new(),
        }),
    };
    let error = match result {
        Err(error)
            if versioned(&after) == items && left.as_ref().ok() == digest_before.as_ref() =>
        {
            return Err(nothing_done(error));
        }
        Err(error) => Some(error.detail),
        Ok(()) => None,
    };
    match left {
        Ok(left) if versioned(&after).is_empty() => {
            if let How::Items(items) = &mut done.how {
                items.after = after;
                items.digest = left;
                items.left = copies_on_disk(root, changes(&items.before));
            }
            Ok(done)
        }
        left => {
            let error = error.or_else(|| left.err().map(|e| e.to_string()));
            Err(partly(error.unwrap_or_default()))
        }
    }
}

fn svn_revert(svn: &SvnCli, root: &Path, items: &[Change]) -> Result<(), RevertError> {
    let tops = tops(items);
    let whole = tops.iter().any(|c| takes_all(c.kind));
    let failed = |error: commit::CommitError| RevertError::new(RevertProblem::Failed, error);
    let list = commit::targets(root, &tops).map_err(failed)?;
    let list = commit::file(&list).map_err(|e| RevertError::new(RevertProblem::Failed, e))?;
    let mut args = words(&["revert", "--quiet", "--non-interactive", "--depth"]);
    args.push(if whole { "infinity" } else { "empty" }.into());
    args.push("--targets".into());
    args.push(commit::option(list.path()).map_err(failed)?.into());
    Ok(run(svn, root, args)?)
}

pub(super) fn undo(svn: &SvnCli, root: &Path, reverted: &Reverted) -> Result<(), RevertError> {
    use RevertProblem::{ChangedAfter, NotUndone, UndoInUse};
    let kept = |error: RevertError| RevertError {
        kept: Some(reverted.kept.clone()),
        ..error
    };
    let error = |problem, detail: String| kept(RevertError::new(problem, detail));
    let items = match &reverted.how {
        How::Lines { file, after } => {
            let place = root.join(&file.path);
            free(&place).map_err(|e| error(UndoInUse, e.to_string()))?;
            let now = sum(&place).map_err(|e| error(UndoInUse, e.to_string()))?;
            if now != *after {
                return Err(error(ChangedAfter, file.path.clone()));
            }
            return put_back(root, file).map_err(|e| error(NotUndone, e.to_string()));
        }
        How::Items(items) => items,
    };
    let changes: Vec<Change> = changes(&items.before).cloned().collect();
    let now = status(svn, root, &changes).map_err(|e| error(NotUndone, e.to_string()))?;
    let files = touched(root, &changes).map_err(|e| error(UndoInUse, e.to_string()))?;
    for file in &files {
        free(file).map_err(|e| error(UndoInUse, e.to_string()))?;
    }
    let digest = digest(&files).map_err(|e| error(UndoInUse, e.to_string()))?;
    let left = copies_on_disk(root, changes.iter());
    if now != items.after || digest != items.digest || left != items.left {
        return Err(error(ChangedAfter, String::new()));
    }

    let result = replay(svn, root, items, &changes);
    if let Err(error) = &result {
        clean_up(svn, root, error);
    }
    let now = status(svn, root, &changes).map_err(|e| error(NotUndone, e.to_string()))?;
    let same = now
        .iter()
        .filter(|c| c.kind != ChangeKind::Unversioned)
        .eq(&changes);
    match result {
        Err(problem) => Err(error(NotUndone, problem.detail)),
        Ok(()) if !same => Err(error(NotUndone, String::new())),
        Ok(()) => Ok(()),
    }
}

/// Does again, step by step, what was reverted.
fn replay(svn: &SvnCli, root: &Path, items: &Items, changes: &[Change]) -> Result<(), RevertError> {
    use ChangeKind::{Added, Deleted, Missing, Replaced};
    let not_written = |e: io::Error| RevertError::new(RevertProblem::NotUndone, e);
    let kept_at = |path: &str| {
        let mut files = items.files.iter();
        files.find(|file| file.path.to_lowercase() == path.to_lowercase())
    };
    let on = |command: &[&str], path: &str| {
        let mut args = words(command);
        args.push("--non-interactive".into());
        args.push(target(root, path));
        run(svn, root, args)
    };

    // The new items, the folders before what is in them. Moves come before deletions,
    // because they may move something out of a deleted folder.
    let mut adding: Vec<&Change> = Vec::new();
    let mut placeholders = Vec::new();
    for step in &items.before {
        let change = &step.change;
        let place = change.on_disk(root);
        let forgotten = change.kind == Missing && !place.exists();
        if !matches!(change.kind, Added | Replaced) && !forgotten {
            continue;
        }
        if change.kind == Replaced {
            on(&["delete", "--quiet", "--keep-local"], &change.path)?;
        }
        if !change.copied {
            if forgotten {
                // It was added and then removed by hand, before it was committed.
                if step.about.folder {
                    fs::create_dir(&place).map_err(not_written)?;
                } else {
                    fs::write(&place, "").map_err(not_written)?;
                }
                placeholders.push(&step.versioned);
            } else if step.about.folder {
                // It may have gone with a copied folder around it.
                fs::create_dir_all(&place).map_err(not_written)?;
            } else if let Some(file) = kept_at(&change.path) {
                // Subversion looks at the content for the type.
                put_back(root, file).map_err(not_written)?;
            }
            adding.push(change);
            continue;
        }
        add(svn, root, &std::mem::take(&mut adding))?;
        if change.kind == Replaced && place.exists() {
            fs::remove_file(&place).map_err(not_written)?;
        }
        let moving = |from: &str| {
            let mut args = words(&["move", "--quiet", "--allow-mixed-revisions"]);
            args.push(target(root, from));
            args
        };
        let mut args = match (&change.moved_from, &step.about.copied_from) {
            (Some(from), _) if only_case(change) => {
                // Subversion takes these two for one, so it goes by way of another name.
                let between = (0..)
                    .map(|at| format!("{}.{at}", change.path))
                    .find(|path| !root.join(path).exists())
                    .unwrap_or_default();
                let mut args = moving(from);
                args.push("--non-interactive".into());
                args.push(local(root, &between).into());
                run(svn, root, args)?;
                moving(&between)
            }
            (Some(from), _) => moving(from),
            (None, Some((url, revision))) => {
                let mut args = words(&["copy", "--quiet"]);
                args.push(format!("{url}@{revision}").into());
                args
            }
            // It came with the folder around it.
            (None, None) => continue,
        };
        if items.left.contains(&change.path) {
            // Its files are as the revert left them, and come again with the copy or
            // from the kept folder.
            if place.is_dir() {
                fs::remove_dir_all(&place).map_err(not_written)?;
            } else if place.exists() {
                writable(&place)
                    .and_then(|()| fs::remove_file(&place))
                    .map_err(not_written)?;
            }
        }
        args.push("--non-interactive".into());
        // Without an `@` at the end: here it would become a part of the name.
        args.push(local(root, &change.path).into());
        run(svn, root, args)?;
    }
    add(svn, root, &adding)?;

    let gone = |path: &str| {
        path.match_indices('/').any(|(end, _)| {
            find(changes, &path[..end])
                .is_some_and(|at| matches!(changes[at].kind, Deleted | Missing))
        })
    };
    for step in &items.before {
        let change = &step.change;
        if gone(&change.path) || step.versioned.is_empty() {
            continue;
        }
        if change.kind == Deleted {
            // What isn't versioned stays, and so does a file that is put back below.
            on(&["delete", "--quiet", "--keep-local"], &change.path)?;
        }
        remove(root, &step.versioned).map_err(not_written)?;
    }
    for versioned in placeholders {
        remove(root, versioned).map_err(not_written)?;
    }
    for file in &items.files {
        put_back(root, file).map_err(not_written)?;
    }
    put_properties(svn, root, items, changes)
}

/// Adds `changes`, each without what is in it.
fn add(svn: &SvnCli, root: &Path, changes: &[&Change]) -> Result<(), RevertError> {
    if changes.is_empty() {
        return Ok(());
    }
    let failed = |error: commit::CommitError| RevertError::new(RevertProblem::Failed, error);
    // `svn` has to see a folder as added before what is in it, and finds its short name
    // on disk either way.
    let list = commit::targets(root, changes).map_err(failed)?;
    let list = commit::file(&list).map_err(|e| RevertError::new(RevertProblem::Failed, e))?;
    let mut args = words(&[
        "add",
        "--quiet",
        "--non-interactive",
        "--no-auto-props",
        "--depth",
        "empty",
        "--targets",
    ]);
    args.push(commit::option(list.path()).map_err(failed)?.into());
    Ok(run(svn, root, args)?)
}

/// Removes the files at `paths`, and the folders that are empty then.
fn remove(root: &Path, paths: &[String]) -> io::Result<()> {
    for path in paths.iter().rev() {
        let place = root.join(path);
        if place.is_dir() {
            // It stays when there is something else in it.
            let _ = fs::remove_dir(&place);
        } else if place.is_file() {
            writable(&place)?;
            fs::remove_file(&place)?;
        }
    }
    Ok(())
}

fn writable(file: &Path) -> io::Result<()> {
    let mut permissions = fs::metadata(file)?.permissions();
    if permissions.readonly() {
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(file, permissions)?;
    }
    Ok(())
}

fn put_back(root: &Path, kept: &Kept) -> io::Result<()> {
    let file = root.join(&kept.path);
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    put(&file, &New::Copy(kept.copy.clone()))?;
    if kept.read_only {
        let mut permissions = fs::metadata(&file)?.permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&file, permissions)?;
    }
    Ok(())
}

/// Gives the items the properties they had. Few differ: most come with the item.
fn put_properties(
    svn: &SvnCli,
    root: &Path,
    items: &Items,
    changes: &[Change],
) -> Result<(), RevertError> {
    let mut now = properties(svn, root, changes)?;
    for step in &items.before {
        let Some(before) = &step.properties else {
            continue;
        };
        let path = &step.change.path;
        let now = now.remove(path).unwrap_or_default();
        for (name, _) in &now {
            if !before.iter().any(|(kept, _)| kept == name) {
                let mut args = words(&["propdel", "--quiet", "--non-interactive", name]);
                args.push(target(root, path));
                run(svn, root, args)?;
            }
        }
        for property in before.iter().filter(|p| !now.contains(p)) {
            let (name, value) = property;
            let failed = |e: String| RevertError::new(RevertProblem::NotUndone, e);
            // Not as an argument: `svn` takes a `*` there for all files.
            let value =
                commit::file(&as_written(name, value)).map_err(|e| failed(e.to_string()))?;
            let mut args = words(&["propset", "--quiet", "--non-interactive", "--force"]);
            if name.starts_with("svn:") {
                args.extend(words(&["--encoding", "UTF-8"]));
            }
            args.extend(words(&[name, "--file"]));
            let file = commit::option(value.path()).map_err(|e| failed(e.to_string()))?;
            args.push(file.into());
            args.push(target(root, path));
            run(svn, root, args)?;
        }
    }
    Ok(())
}

/// How the lines of a file are found in its bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Encoding {
    /// UTF-8, or any other in which a line ends with the byte 10.
    Bytes,
    Utf16([u8; 2]),
}

/// A file taken apart into the lines that [`decode::text`] shows.
struct Lines<'a> {
    bytes: &'a [u8],
    encoding: Encoding,
    /// Where each line starts, and the end of the file.
    starts: Vec<usize>,
}

impl<'a> Lines<'a> {
    fn new(bytes: &'a [u8]) -> Lines<'a> {
        let (encoding, head) = match bytes {
            [0xEF, 0xBB, 0xBF, ..] => (Encoding::Bytes, 3),
            [0xFF, 0xFE, ..] => (Encoding::Utf16([10, 0]), 2),
            [0xFE, 0xFF, ..] => (Encoding::Utf16([0, 10]), 2),
            _ => (Encoding::Bytes, 0),
        };
        let mut starts = vec![head];
        match encoding {
            Encoding::Bytes => {
                let ends = bytes.iter().enumerate().skip(head);
                starts.extend(ends.filter(|(_, b)| **b == b'\n').map(|(at, _)| at + 1));
            }
            Encoding::Utf16(end) => {
                let units = bytes[head..].as_chunks::<2>().0.iter().enumerate();
                let ends = units.filter(|(_, unit)| **unit == end);
                starts.extend(ends.map(|(at, _)| head + 2 * at + 2));
            }
        }
        if starts.last() != Some(&bytes.len()) {
            starts.push(bytes.len());
        }
        Lines {
            bytes,
            encoding,
            starts,
        }
    }

    fn count(&self) -> usize {
        self.starts.len() - 1
    }

    fn get(&self, lines: Range<usize>) -> Option<&'a [u8]> {
        self.bytes
            .get(*self.starts.get(lines.start)?..*self.starts.get(lines.end)?)
    }

    /// `text` in this file's encoding. Only used for line ends.
    fn encode(&self, text: &[u8]) -> Vec<u8> {
        match self.encoding {
            Encoding::Bytes => text.to_vec(),
            Encoding::Utf16([0, _]) => text.iter().flat_map(|b| [0, *b]).collect(),
            Encoding::Utf16(_) => text.iter().flat_map(|b| [*b, 0]).collect(),
        }
    }

    /// How every line in `ranges` ends, if they all end alike.
    fn ending(&self, ranges: impl IntoIterator<Item = usize>) -> Option<&'static [u8]> {
        let mut found = None;
        for line in ranges {
            let line = self.get(line..line + 1)?;
            let ending: &[u8] = if line.ends_with(&self.encode(b"\r\n")) {
                b"\r\n"
            } else if line.ends_with(&self.encode(b"\n")) {
                b"\n"
            } else {
                continue; // The last line of the file.
            };
            if *found.get_or_insert(ending) != ending {
                return None;
            }
        }
        found
    }
}

/// `new` with the lines of `swaps` taken from `old`. They get the line ends of the rest
/// of the file, when that ends all its lines alike. `None` when they don't fit.
fn swapped(old: &[u8], new: &[u8], swaps: &[Swap]) -> Option<Vec<u8>> {
    let (old, new) = (Lines::new(old), Lines::new(new));
    // An empty file has no encoding of its own.
    if old.encoding != new.encoding && old.count() > 0 && new.count() > 0 {
        return None;
    }
    let staying = {
        let mut from = 0;
        let mut staying = Vec::new();
        for swap in swaps {
            if swap.new.start < from || swap.new.end < swap.new.start {
                return None;
            }
            staying.push(from..swap.new.start);
            from = swap.new.end;
        }
        if from > new.count() {
            return None;
        }
        staying.push(from..new.count());
        staying
    };
    let ending = new.ending(staying.iter().cloned().flatten());
    let mut out = new.bytes[..new.starts[0]].to_vec();
    let head = out.len();
    let line_end = new.encode(ending.or(old.ending(0..old.count())).unwrap_or(b"\n"));
    let push = |out: &mut Vec<u8>, part: &[u8]| {
        // The last line of a file may have no end.
        let open = out.len() > head && !Lines::new(out).ends_with_line();
        if open && !part.is_empty() {
            out.extend(&line_end);
        }
        out.extend(part);
    };
    for (at, range) in staying.iter().enumerate() {
        push(&mut out, new.get(range.clone())?);
        let Some(swap) = swaps.get(at) else { continue };
        for line in swap.old.clone() {
            let line = old.get(line..line + 1)?;
            let bare = [b"\r\n".as_slice(), b"\n"]
                .iter()
                .find_map(|end| line.strip_suffix(old.encode(end).as_slice()));
            match (bare, ending) {
                (Some(bare), Some(ending)) => push(&mut out, &[bare, &new.encode(ending)].concat()),
                _ => push(&mut out, line),
            }
        }
    }
    Some(out)
}

impl Lines<'_> {
    fn ends_with_line(&self) -> bool {
        self.bytes.ends_with(&self.encode(b"\n"))
    }
}

pub(super) fn revert_lines(
    svn: &SvnCli,
    root: &Path,
    change: &Change,
    (old_shown, new_shown): (&str, &str),
    swaps: &[Swap],
    kept: &Path,
) -> Result<Reverted, RevertError> {
    use RevertProblem::{Changed, InUse, NotKept, NotWritten};
    let place = change.on_disk(root);
    let now = status(svn, root, std::slice::from_ref(change))?;
    if !now.contains(change) {
        return Err(RevertError::new(Changed, ""));
    }
    let old = svn.base(root, &change.path, &Cancel::default())?;
    free(&place).map_err(|e| RevertError::new(InUse, e))?;
    let read = fs::File::open(&place).map_err(|e| RevertError::new(InUse, e))?;
    let new = read_limited(&mut { read })?;
    let is = |bytes: &[u8], shown: &str| decode::text(bytes.to_vec()).as_deref() == Some(shown);
    if !is(&old, old_shown) || !is(&new, new_shown) {
        return Err(RevertError::new(Changed, ""));
    }
    let result = swapped(&old, &new, swaps).ok_or_else(|| {
        RevertError::unsupported("The encoding of this file changed. Revert the whole file.")
    })?;
    if result == new {
        return Err(RevertError::unsupported(
            "These lines differ only in how they end. Revert the whole file.",
        ));
    }

    let folder = files::new_kept(kept, change.file_name());
    let folder = folder.map_err(|e| RevertError::new(NotKept, e))?;
    let undone = |problem, error: io::Error| {
        let _ = fs::remove_dir_all(&folder);
        RevertError::new(problem, error)
    };
    let path = spelled(root, &change.path);
    let mut copies = keep(root, &folder, &[path]).map_err(|e| undone(NotKept, e))?;
    let file = copies.remove(0);
    if fs::read(&file.copy).ok().as_ref() != Some(&new) {
        return Err(undone(Changed, io::Error::other("")));
    }
    put(&place, &New::Bytes(result)).map_err(|e| undone(NotWritten, e))?;
    let after = sum(&place).map_err(|e| RevertError {
        kept: Some(folder.clone()),
        ..RevertError::new(RevertProblem::Partly, e)
    })?;
    Ok(Reverted {
        kept: folder,
        how: How::Lines { file, after },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ChangeKind::*;

    fn change(path: &str, kind: ChangeKind) -> Change {
        Change {
            path: path.into(),
            kind,
            ..Change::default()
        }
    }

    fn paths(mut changes: Vec<Change>, path: &str) -> Vec<String> {
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        let found = covered(&changes, path);
        found.iter().map(|at| changes[*at].path.clone()).collect()
    }

    #[test]
    fn a_folder_takes_what_is_in_it_and_a_changed_property_does_not() {
        let changes = |kind| {
            vec![
                change("d", kind),
                change("d-e", Modified),
                change("d/a", Modified),
                change("d/loose", Unversioned),
            ]
        };
        assert_eq!(paths(changes(Added), "d"), ["d", "d/a"]);
        assert_eq!(paths(changes(Properties), "d"), ["d"]);
        assert_eq!(paths(changes(Added), "d/a"), ["d/a"]);
        // It can't come back without its folder.
        assert_eq!(paths(changes(Deleted), "d/a"), ["d", "d/a"]);
        assert!(paths(changes(Added), "elsewhere").is_empty());
    }

    #[test]
    fn both_halves_of_a_move_go_back_with_what_was_moved_out() {
        let changes = || {
            vec![
                Change {
                    moved_to: Some("new".into()),
                    ..change("old", Deleted)
                },
                Change {
                    moved_from: Some("old".into()),
                    copied: true,
                    ..change("new", Added)
                },
                Change {
                    moved_to: Some("out".into()),
                    ..change("new/a", Deleted)
                },
                Change {
                    moved_from: Some("new/a".into()),
                    copied: true,
                    ..change("out", Added)
                },
                change("other", Modified),
            ]
        };
        for path in ["old", "new"] {
            assert_eq!(paths(changes(), path), ["new", "new/a", "old", "out"]);
        }
        assert_eq!(paths(changes(), "out"), ["new/a", "out"]);
    }

    fn swap(old: Range<usize>, new: Range<usize>) -> Swap {
        Swap { old, new }
    }

    fn text(old: &[u8], new: &[u8], swaps: &[Swap]) -> String {
        String::from_utf8(swapped(old, new, swaps).unwrap()).unwrap()
    }

    #[test]
    fn lines_change_places_and_the_rest_stays() {
        let (old, new) = (b"a\nb\nc\nd\n", b"a\nB\nc\nd\ne\n");
        assert_eq!(text(old, new, &[swap(1..2, 1..2)]), "a\nb\nc\nd\ne\n");
        assert_eq!(text(old, new, &[swap(4..4, 4..5)]), "a\nB\nc\nd\n");
        let all = [swap(1..2, 1..2), swap(4..4, 4..5)];
        assert_eq!(text(old, new, &all).as_bytes(), old);
        assert_eq!(text(b"a\nb\n", b"a\n", &[swap(1..2, 1..1)]), "a\nb\n");
        assert_eq!(text(b"a\n", b"", &[swap(0..1, 0..0)]), "a\n");
        // Out of range, or out of order.
        assert!(swapped(old, new, &[swap(1..2, 1..9)]).is_none());
        assert!(swapped(old, new, &[swap(1..9, 1..2)]).is_none());
        assert!(swapped(old, new, &[swap(0..0, 3..4), swap(0..0, 1..2)]).is_none());
    }

    #[test]
    fn returned_lines_end_as_the_rest_of_the_file() {
        let (old, new) = (b"a\nb\nc\n", b"a\r\nB\r\nc\r\n");
        assert_eq!(text(old, new, &[swap(1..2, 1..2)]), "a\r\nb\r\nc\r\n");
        // With no rest, they are as they were.
        assert_eq!(text(old, new, &[swap(0..3, 0..3)]).as_bytes(), old);
        // A mixed file keeps its mix.
        assert_eq!(
            text(b"a\r\nb\r\nc\n", b"a\r\nB\nc\n", &[swap(1..2, 1..2)]),
            "a\r\nb\r\nc\n"
        );
    }

    #[test]
    fn a_missing_end_at_the_end_never_joins_two_lines() {
        assert_eq!(text(b"a\nb", b"a\nc\n", &[swap(1..2, 1..1)]), "a\nb\nc\n");
        assert_eq!(text(b"a\nb\n", b"a\nc", &[swap(1..2, 2..2)]), "a\nc\nb\n");
        assert_eq!(text(b"a\nb", b"a\nb\n", &[swap(1..2, 1..2)]), "a\nb");
        assert_eq!(text(b"b", b"b\n", &[swap(0..1, 0..1)]), "b");
    }

    #[test]
    fn other_encodings_keep_their_bytes() {
        let wide = |text: &str, be: bool| -> Vec<u8> {
            let unit = |u: u16| if be { u.to_be_bytes() } else { u.to_le_bytes() };
            let text = format!("\u{FEFF}{text}");
            text.encode_utf16().flat_map(unit).collect()
        };
        for be in [false, true] {
            // U+0A0A has the byte of a line end twice, and is none.
            let (old, new) = (wide("ਊ\r\nb\r\n", be), wide("ਊ\r\nB\r\nc\r\n", be));
            assert_eq!(
                swapped(&old, &new, &[swap(1..2, 1..2)]).unwrap(),
                wide("ਊ\r\nb\r\nc\r\n", be)
            );
            assert!(swapped(b"a\nb\n", &new, &[swap(1..2, 1..2)]).is_none());
        }
        assert_eq!(
            swapped(b"caf\xE9\n1\n", b"caf\xE9\n2\n\xFF\n", &[swap(1..2, 1..2)]).unwrap(),
            b"caf\xE9\n1\n\xFF\n"
        );
        assert_eq!(
            swapped(b"a\n", b"\xEF\xBB\xBFb\n", &[swap(0..1, 0..1)]).unwrap(),
            b"\xEF\xBB\xBFa\n"
        );
    }
}
