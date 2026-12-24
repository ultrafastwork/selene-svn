//! Conflicts: what is in one, and resolving it without losing anybody's work.

use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    hash::{DefaultHasher, Hasher},
    io::{self, BufReader, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    thread,
    time::{Duration, SystemTime},
};

use super::{
    Cancel, Change, ChangeKind, SvnCli, SvnError,
    cli::{MAX_FILE, read_limited, target},
    xml,
};

/// How long the versions from before a resolve are kept.
const KEPT_FOR: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// A conflict as it was read. [`resolve`] refuses when it is no longer like this.
#[derive(Debug, Clone)]
pub struct Conflict {
    pub shape: Shape,
    /// The revision their version is from.
    pub revision: Option<u64>,
    seen: Seen,
}

#[derive(Debug, Clone)]
pub enum Shape {
    /// The two texts, merged where they could be.
    Text(Merged),
    /// It can't be merged as text: one of the two files is kept whole. Their sizes.
    Whole {
        mine: u64,
        theirs: u64,
    },
    Property,
    TextAndProperty,
    /// A file or folder that was moved, deleted or added; in words.
    Tree(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Mine,
    Theirs,
}

/// What takes the place of one conflict in a text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Mine,
    Theirs,
    /// Mine, then theirs.
    Both,
    /// Theirs, then mine.
    BothSwapped,
}

#[derive(Debug, Clone)]
pub enum Resolution {
    /// One for each conflict of the text.
    Choices(Vec<Choice>),
    /// The whole new text, with `\n` line ends.
    Text(String),
    Whole(Side),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolveProblem {
    Changed,
    InUse,
    NotKept,
    NotWritten,
    NotRecorded,
    Other,
}

impl ResolveProblem {
    /// What happened and what to do about it.
    pub fn explanation(self) -> &'static str {
        match self {
            ResolveProblem::Changed => {
                "This file changed since it was read here, so nothing was written. Your choices are still here."
            }
            ResolveProblem::InUse => {
                "Another program is using this file, so nothing was written. Close it there, then try again."
            }
            ResolveProblem::NotKept => {
                "Selene couldn't keep a copy of the versions from before, so nothing was written."
            }
            ResolveProblem::NotWritten => {
                "The result couldn't be written, so the file is as it was."
            }
            ResolveProblem::NotRecorded => {
                "The result is in the file, but Subversion didn't mark it as resolved. Close other Subversion programs, then press Refresh and try again."
            }
            ResolveProblem::Other => "The conflict couldn't be resolved.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveError {
    pub problem: ResolveProblem,
    /// Subversion's or Windows' own words.
    pub detail: String,
}

impl ResolveError {
    fn new(problem: ResolveProblem, detail: impl ToString) -> ResolveError {
        ResolveError {
            problem,
            detail: detail.to_string(),
        }
    }
}

impl From<SvnError> for ResolveError {
    fn from(error: SvnError) -> ResolveError {
        ResolveError::new(ResolveProblem::Other, error)
    }
}

/// What `svn info` says about a conflict.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Recorded {
    pub text: bool,
    pub property: bool,
    pub tree: Option<String>,
    /// Their revision.
    pub revision: Option<u64>,
    /// The files Subversion put beside it. There is no `mine` when it took the file
    /// for a binary one: then the file itself is mine.
    pub base: Option<PathBuf>,
    pub mine: Option<PathBuf>,
    pub theirs: Option<PathBuf>,
}

/// The size and hash of a file, or `None` when it isn't there.
type Sum = Option<(u64, u64)>;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    recorded: Recorded,
    file: Sum,
    mine: Sum,
    theirs: Sum,
}

impl Seen {
    fn of(recorded: Recorded, file: &Path) -> io::Result<Seen> {
        let beside = |path: &Option<PathBuf>| path.as_deref().map_or(Ok(None), sum);
        Ok(Seen {
            file: sum(file)?,
            mine: beside(&recorded.mine)?,
            theirs: beside(&recorded.theirs)?,
            recorded,
        })
    }
}

fn sum(path: &Path) -> io::Result<Sum> {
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

impl Conflict {
    /// Whether nothing changed between the two, on disk or in Subversion.
    pub fn same_as(&self, other: &Conflict) -> bool {
        self.seen == other.seen
    }
}

/// How the lines of a text end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ending {
    Lf,
    Crlf,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Piece {
    Same(Range<usize>),
    Conflict {
        mine: Range<usize>,
        base: Range<usize>,
        theirs: Range<usize>,
    },
}

/// A file with conflict markers, taken apart. The bytes stay as they are, so choosing
/// never changes an encoding or a line end.
#[derive(Debug, Clone)]
pub struct Merged {
    bytes: Vec<u8>,
    pieces: Vec<Piece>,
    /// `None` when typing in it would change more than what is typed.
    ending: Option<Ending>,
}

/// A piece of the text as it shows, with `\n` line ends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    Same(String),
    Conflict {
        mine: String,
        base: String,
        theirs: String,
    },
}

const BOM: &[u8] = b"\xEF\xBB\xBF";

impl Merged {
    fn new(bytes: Vec<u8>, base: &[u8], mine: &[u8], theirs: &[u8]) -> Merged {
        let start = if bytes.starts_with(BOM) { BOM.len() } else { 0 };
        // Markers that were changed by hand can't be told apart. Then it is one text.
        let pieces = take_apart(&bytes, start, base, mine, theirs)
            .unwrap_or_else(|| vec![Piece::Same(start..bytes.len())]);
        let text = &bytes[start..];
        let count = |byte| text.iter().filter(|b| **b == byte).count();
        let pairs = text.windows(2).filter(|w| w == b"\r\n").count();
        let ending = match (count(b'\n'), count(b'\r')) {
            _ if std::str::from_utf8(text).is_err() => None,
            (_, 0) => Some(Ending::Lf),
            (lf, cr) if lf == pairs && cr == pairs => Some(Ending::Crlf),
            _ => None,
        };
        Merged {
            bytes,
            pieces,
            ending,
        }
    }

    /// Whether the result may be typed in.
    pub fn editable(&self) -> bool {
        self.ending.is_some()
    }

    pub fn parts(&self) -> Vec<Part> {
        let shown = |range: &Range<usize>| {
            let text = String::from_utf8_lossy(&self.bytes[range.clone()]);
            if text.contains('\r') {
                text.replace("\r\n", "\n").replace('\r', "\n")
            } else {
                text.into_owned()
            }
        };
        let parts = self.pieces.iter().map(|piece| match piece {
            Piece::Same(range) => Part::Same(shown(range)),
            Piece::Conflict { mine, base, theirs } => Part::Conflict {
                mine: shown(mine),
                base: shown(base),
                theirs: shown(theirs),
            },
        });
        parts.collect()
    }

    /// The file with `choices` in the places of the conflicts, in their order.
    fn chosen(&self, choices: &[Choice]) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(self.bytes.len());
        if self.bytes.starts_with(BOM) {
            out.extend(BOM);
        }
        let mut choices = choices.iter();
        for piece in &self.pieces {
            match piece {
                Piece::Same(range) => out.extend(&self.bytes[range.clone()]),
                Piece::Conflict { mine, theirs, .. } => {
                    let (mine, theirs) = (&self.bytes[mine.clone()], &self.bytes[theirs.clone()]);
                    let (first, second): (_, &[u8]) = match choices.next()? {
                        Choice::Mine => (mine, b""),
                        Choice::Theirs => (theirs, b""),
                        Choice::Both => (mine, theirs),
                        Choice::BothSwapped => (theirs, mine),
                    };
                    out.extend(first);
                    // The last line of a file may have no end.
                    if !first.is_empty() && !second.is_empty() && !first.ends_with(b"\n") {
                        let crlf = self.bytes.windows(2).any(|w| w == b"\r\n");
                        out.extend(if crlf { &b"\r\n"[..] } else { b"\n" });
                    }
                    out.extend(second);
                }
            }
        }
        choices.next().is_none().then_some(out)
    }

    /// `text` as the bytes of this file.
    fn typed(&self, text: &str) -> Option<Vec<u8>> {
        let mut out = Vec::with_capacity(text.len() + BOM.len());
        if self.bytes.starts_with(BOM) {
            out.extend(BOM);
        }
        match self.ending? {
            Ending::Lf => out.extend(text.as_bytes()),
            Ending::Crlf => out.extend(text.replace('\n', "\r\n").as_bytes()),
        }
        Some(out)
    }
}

/// Whether `text` still has a line that starts or ends a conflict.
pub fn has_markers(text: &str) -> bool {
    text.lines()
        .any(|line| line.starts_with("<<<<<<< .") || line.starts_with(">>>>>>> ."))
}

/// Where `head` and one of `labels` end `line`. A label that ends with `r` goes on with
/// a revision.
fn marker(line: &[u8], head: &[u8], labels: &[&[u8]]) -> Option<usize> {
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    labels.iter().find_map(|label| {
        let mut rest = line;
        if label.ends_with(b"r") {
            let digits = line.iter().rev().take_while(|b| b.is_ascii_digit()).count();
            rest = &line[..line.len() - digits];
            if digits == 0 {
                return None;
            }
        }
        Some(rest.strip_suffix(*label)?.strip_suffix(head)?.len())
    })
}

/// Finds the conflicts Subversion marked in `bytes`, or `None` when the markers are not
/// as it writes them. `base`, `mine` and `theirs` are the files beside it.
///
/// A side whose last line has no line end is followed by the next marker on that line.
fn take_apart(
    bytes: &[u8],
    start: usize,
    base: &[u8],
    mine: &[u8],
    theirs: &[u8],
) -> Option<Vec<Piece>> {
    let mut lines = Vec::new();
    let mut at = start;
    for line in bytes[start..].split_inclusive(|b| *b == b'\n') {
        lines.push(at..at + line.len());
        at += line.len();
    }
    let find = |line: &Range<usize>, head: &[u8], labels: &[&[u8]]| {
        marker(&bytes[line.clone()], head, labels).map(|offset| line.start + offset)
    };
    // The part from `from` to a marker at `to`, which may be on a line of its own, or
    // after the end of a whole file.
    let part = |from: usize, to: usize, line: &Range<usize>, whole: &[u8]| {
        let part = from..to;
        (to == line.start || whole.ends_with(&bytes[part.clone()])).then_some(part)
    };
    let within = |part: &Range<usize>, whole: &[u8]| {
        part.is_empty()
            || whole
                .windows(part.len())
                .any(|found| found == &bytes[part.clone()])
    };
    let mut pieces = Vec::new();
    let mut same = start;
    let mut line = 0;
    while line < lines.len() {
        let opens = find(&lines[line], b"<<<<<<< ", &[b".mine", b".working"]);
        if opens != Some(lines[line].start) {
            line += 1;
            continue;
        }
        let from = lines[line].end;
        let (middle, mine) = (line + 1..lines.len()).find_map(|at| {
            let to = find(&lines[at], b"||||||| ", &[b".merge-left.r", b".r"])?;
            Some((at, part(from, to, &lines[at], mine)?))
        })?;
        let from = lines[middle].end;
        let mut separators = Vec::new();
        let (last, base, theirs) = (middle + 1..lines.len()).find_map(|at| {
            if let Some(to) = find(&lines[at], b">>>>>>> ", &[b".merge-right.r", b".r"]) {
                let mut found = separators.iter().filter_map(|(separator, base)| {
                    let separator: &usize = separator;
                    let theirs = part(lines[*separator].end, to, &lines[at], theirs)?;
                    Some((at, Range::clone(base), theirs))
                });
                // A line of `=======` may also be in one of the texts.
                return match separators.len() {
                    1 => found.next(),
                    _ => found.find(|(_, b, t)| within(b, base) && within(t, theirs)),
                };
            }
            if let Some(to) = find(&lines[at], b"=======", &[b""]) {
                separators.extend(part(from, to, &lines[at], base).map(|base| (at, base)));
            }
            None
        })?;
        pieces.push(Piece::Same(same..lines[line].start));
        pieces.push(Piece::Conflict { mine, base, theirs });
        same = lines[last].end;
        line = last + 1;
    }
    pieces.push(Piece::Same(same..bytes.len()));
    Some(pieces)
}

/// Marks the files that Subversion put beside the conflicts in `changes`: they are not
/// the user's, and go away once the conflict is resolved.
pub fn mark_beside(changes: &mut [Change]) {
    let conflicts: HashSet<String> = changes
        .iter()
        .filter(|c| c.kind == ChangeKind::Conflicted)
        .map(|c| c.path.clone())
        .collect();
    if conflicts.is_empty() {
        return;
    }
    for change in changes {
        if change.kind == ChangeKind::Unversioned && is_beside(change, &conflicts) {
            change.kind = ChangeKind::BesideConflict;
        }
    }
}

fn is_beside(change: &Change, conflicts: &HashSet<String>) -> bool {
    let name = change.file_name();
    if name.starts_with("dir_conflicts") && name.ends_with(".prej") {
        let folder = match change.folder() {
            "" => ".",
            folder => folder,
        };
        return conflicts.contains(folder);
    }
    let start = change.path.len() - name.len();
    name.match_indices('.').any(|(dot, _)| {
        is_suffix(&name[dot + 1..]) && conflicts.contains(&change.path[..start + dot])
    })
}

/// Whether Subversion ends a name with `suffix`. It puts a number before it when there
/// was such a file already.
fn is_suffix(suffix: &str) -> bool {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let suffix = match suffix.split_once('.') {
        Some((number, rest)) if is_number(number) => rest,
        _ => suffix,
    };
    let revision = ["merge-left.r", "merge-right.r", "r"]
        .iter()
        .find_map(|start| suffix.strip_prefix(start));
    matches!(suffix, "mine" | "working" | "prej") || revision.is_some_and(is_number)
}

fn recorded(svn: &SvnCli, root: &Path, path: &str, cancel: &Cancel) -> Result<Recorded, SvnError> {
    let args = [
        "info".as_ref(),
        "--xml".as_ref(),
        "--non-interactive".as_ref(),
        &*target(root, path),
    ];
    svn.run_in(Some(root), args, cancel, |out| {
        xml::conflict(BufReader::new(out))
    })
}

/// Reads the conflict of the item at `path`.
pub(super) fn read(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    cancel: &Cancel,
) -> Result<Conflict, SvnError> {
    let recorded = recorded(svn, root, path, cancel)?;
    let file = root.join(path);
    let revision = recorded.revision;
    // Before the texts are read: a change in between then shows as one.
    let seen = Seen::of(recorded.clone(), &file).map_err(|e| SvnError::Io(e.to_string()))?;
    let shape = match (&recorded.tree, recorded.text, recorded.property) {
        (Some(story), ..) => Shape::Tree(story.clone()),
        (None, true, true) => Shape::TextAndProperty,
        (None, false, true) => Shape::Property,
        (None, true, false) => text_shape(&recorded, &file, &seen)?,
        (None, false, false) => {
            return Err(SvnError::Failed(
                "This is no longer in conflict. Press Refresh.".to_owned(),
            ));
        }
    };
    Ok(Conflict {
        shape,
        revision,
        seen,
    })
}

fn text_shape(recorded: &Recorded, file: &Path, seen: &Seen) -> Result<Shape, SvnError> {
    let size = |sum: Sum| sum.map_or(0, |(size, _)| size);
    let whole = Shape::Whole {
        mine: size(seen.mine.or(seen.file)),
        theirs: size(seen.theirs),
    };
    if recorded.mine.is_none() || size(seen.file) > MAX_FILE {
        return Ok(whole);
    }
    let read = |path: Option<&Path>| match path {
        Some(path) if path.is_file() => File::open(path)
            .map_err(|e| SvnError::Failed(format!("{}: {e}", path.display())))
            .and_then(|mut file| read_limited(&mut file)),
        _ => Ok(Vec::new()),
    };
    let bytes = read(Some(file))?;
    if bytes.contains(&0) {
        return Ok(whole);
    }
    let beside = |path: &Option<PathBuf>| read(path.as_deref());
    match (
        beside(&recorded.base),
        beside(&recorded.mine),
        beside(&recorded.theirs),
    ) {
        (Ok(base), Ok(mine), Ok(theirs)) => {
            Ok(Shape::Text(Merged::new(bytes, &base, &mine, &theirs)))
        }
        (Err(SvnError::TooLarge), ..)
        | (_, Err(SvnError::TooLarge), _)
        | (.., Err(SvnError::TooLarge)) => Ok(whole),
        (Err(error), ..) | (_, Err(error), _) | (.., Err(error)) => Err(error),
    }
}

/// Puts the result in the file and marks the conflict as resolved. Returns the folder
/// in `kept` with the versions from before.
///
/// `svn` is only ever asked to accept the file as it is. Its other choices overwrite
/// what was edited since, and one that fails halfway can end the conflict with the
/// markers still in the file.
pub(super) fn resolve(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    conflict: &Conflict,
    resolution: &Resolution,
    kept: &Path,
) -> Result<PathBuf, ResolveError> {
    use ResolveProblem::{Changed, InUse, NotKept, NotRecorded, NotWritten, Other};
    let never = Cancel::default();
    let file = root.join(path);
    let now = recorded(svn, root, path, &never)?;
    let beside: Vec<PathBuf> = [&now.base, &now.mine, &now.theirs]
        .into_iter()
        .flatten()
        .cloned()
        .collect();
    for path in beside.iter().chain([&file]) {
        free(path).map_err(|e| ResolveError::new(InUse, e))?;
    }
    let seen = Seen::of(now, &file).map_err(|e| ResolveError::new(InUse, e))?;
    if seen != conflict.seen {
        return Err(ResolveError::new(Changed, ""));
    }
    let wrong = || ResolveError::new(Other, "The choices don't fit this conflict.");
    let new = match (&conflict.shape, resolution) {
        (Shape::Text(merged), Resolution::Choices(choices)) => {
            New::Bytes(merged.chosen(choices).ok_or_else(wrong)?)
        }
        (Shape::Text(merged), Resolution::Text(text)) => {
            New::Bytes(merged.typed(text).ok_or_else(wrong)?)
        }
        (Shape::Whole { .. }, Resolution::Whole(side)) => {
            let from = match side {
                Side::Mine => seen.recorded.mine.clone(),
                Side::Theirs => Some(seen.recorded.theirs.clone().ok_or_else(wrong)?),
            };
            from.map_or(New::AsItIs, New::Copy)
        }
        _ => return Err(wrong()),
    };
    let copies = keep(kept, &file, seen.recorded.mine.as_deref())
        .map_err(|e| ResolveError::new(NotKept, e))?;
    put(&file, &new).map_err(|e| ResolveError::new(NotWritten, e))?;

    let args = [
        "resolve".as_ref(),
        "--non-interactive".as_ref(),
        "--accept".as_ref(),
        "working".as_ref(),
        &*target(root, path),
    ];
    if let Err(error) = svn.run_in(Some(root), args, &never, read_limited) {
        // It may have left the working copy locked, with its last steps in a list.
        let args = ["cleanup", "--non-interactive", "."];
        let cleaned = svn.run_in(Some(root), args, &never, read_limited);
        let after = recorded(svn, root, path, &never);
        if cleaned.is_err() || after.map_or(true, |after| after.text) {
            return Err(ResolveError::new(NotRecorded, error));
        }
    }
    Ok(copies)
}

enum New {
    AsItIs,
    Bytes(Vec<u8>),
    Copy(PathBuf),
}

/// Fails when another program has `path` open. Some only look at it for a moment.
fn free(path: &Path) -> io::Result<()> {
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

/// Copies the file as it is, and mine if there is one, to a new folder in `kept`.
fn keep(kept: &Path, file: &Path, mine: Option<&Path>) -> io::Result<PathBuf> {
    forget_old(kept);
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let seconds = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    fs::create_dir_all(kept)?;
    let folder = (0..)
        .map(|more| kept.join(format!("{name} {}", seconds + more)))
        .find_map(|folder| match fs::create_dir(&folder) {
            Ok(()) => Some(Ok(folder)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
            Err(error) => Some(Err(error)),
        })
        .ok_or(io::ErrorKind::AlreadyExists)??;
    for path in [Some(file), mine].into_iter().flatten() {
        let Some(name) = path.file_name().filter(|_| path.is_file()) else {
            continue;
        };
        // Not `fs::copy`, which copies a read-only mark too.
        let mut copy = File::create(folder.join(name))?;
        io::copy(&mut File::open(path)?, &mut copy)?;
        copy.sync_all()?;
    }
    Ok(folder)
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
fn put(file: &Path, new: &New) -> io::Result<()> {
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

    fn merged(text: &str, base: &str, mine: &str, theirs: &str) -> Merged {
        Merged::new(
            text.as_bytes().to_vec(),
            base.as_bytes(),
            mine.as_bytes(),
            theirs.as_bytes(),
        )
    }

    fn conflict(mine: &str, base: &str, theirs: &str) -> Part {
        Part::Conflict {
            mine: mine.into(),
            base: base.into(),
            theirs: theirs.into(),
        }
    }

    fn same(text: &str) -> Part {
        Part::Same(text.into())
    }

    fn chosen(merged: &Merged, choice: Choice) -> String {
        String::from_utf8(merged.chosen(&[choice]).unwrap()).unwrap()
    }

    #[test]
    fn markers_are_taken_apart_and_put_together() {
        let text = "one\r\n<<<<<<< .mine\r\nM\r\n||||||| .r1\r\nB\r\n=======\r\nT\r\n>>>>>>> .r2\r\nend\r\n";
        let found = merged(text, "", "", "");
        assert!(found.editable());
        assert_eq!(
            found.parts(),
            [same("one\n"), conflict("M\n", "B\n", "T\n"), same("end\n")]
        );
        assert_eq!(chosen(&found, Choice::Mine), "one\r\nM\r\nend\r\n");
        assert_eq!(chosen(&found, Choice::Theirs), "one\r\nT\r\nend\r\n");
        assert_eq!(chosen(&found, Choice::Both), "one\r\nM\r\nT\r\nend\r\n");
        assert_eq!(
            chosen(&found, Choice::BothSwapped),
            "one\r\nT\r\nM\r\nend\r\n"
        );
        assert_eq!(found.typed("a\nb").unwrap(), b"a\r\nb");
        // One choice for each conflict, no more and no less.
        assert!(found.chosen(&[]).is_none());
        assert!(found.chosen(&[Choice::Mine; 2]).is_none());
    }

    #[test]
    fn a_merge_has_other_markers() {
        let text =
            "<<<<<<< .working\nM\n||||||| .merge-left.r2\n=======\n>>>>>>> .merge-right.r5\n";
        let found = merged(text, "", "", "");
        assert_eq!(found.parts()[1], conflict("M\n", "", ""));
        assert_eq!(chosen(&found, Choice::Theirs), "");
    }

    #[test]
    fn a_last_line_without_an_end_shares_it_with_the_marker() {
        let text = "one\n<<<<<<< .mine\nM||||||| .r1\nB=======\nT>>>>>>> .r2\n";
        let found = merged(text, "one\nB", "one\nM", "one\nT");
        assert_eq!(found.parts()[1], conflict("M", "B", "T"));
        assert_eq!(chosen(&found, Choice::Mine), "one\nM");
        assert_eq!(chosen(&found, Choice::Both), "one\nM\nT");
    }

    #[test]
    fn a_line_of_equal_signs_in_a_text_is_not_a_marker() {
        let text = "<<<<<<< .mine\nM\n=======\n||||||| .r1\nB\n=======\n=======\nT\n=======\n>>>>>>> .r2\n";
        let found = merged(text, "B\n=======\n", "M\n=======\n", "T\n=======\n");
        assert_eq!(
            found.parts()[1],
            conflict("M\n=======\n", "B\n=======\n", "T\n=======\n")
        );
    }

    #[test]
    fn markers_changed_by_hand_are_left_to_the_user() {
        let text = "<<<<<<< .mine\nM\n=======\nT\n>>>>>>> .r2\n";
        let found = merged(text, "", "", "");
        assert_eq!(found.parts(), [same(text)]);
        assert!(has_markers(text));
        assert!(!has_markers("a <<<<<<< .mine\n=======\n"));
    }

    #[test]
    fn a_text_that_typing_would_change_is_not_editable() {
        assert!(!merged("a\r\nb\n", "", "", "").editable());
        assert!(!merged("a\rb", "", "", "").editable());
        assert!(!Merged::new(b"caf\xE9\n".to_vec(), b"", b"", b"").editable());
        let with_bom = merged("\u{FEFF}a\n", "", "", "");
        assert_eq!(with_bom.parts(), [same("a\n")]);
        assert_eq!(with_bom.typed("b\n").unwrap(), b"\xEF\xBB\xBFb\n");
        assert_eq!(with_bom.chosen(&[]).unwrap(), b"\xEF\xBB\xBFa\n");
    }

    #[test]
    fn only_subversions_own_files_are_beside_a_conflict() {
        let change = |path: &str, kind| Change {
            path: path.into(),
            kind,
            ..Change::default()
        };
        let mut changes = vec![
            change("a.txt", ChangeKind::Conflicted),
            change("dir", ChangeKind::Conflicted),
            change("ok.txt", ChangeKind::Modified),
        ];
        let beside = [
            "a.txt.mine",
            "a.txt.2.mine",
            "a.txt.r12",
            "a.txt.prej",
            "a.txt.working",
            "a.txt.merge-left.r2",
            "dir/dir_conflicts.prej",
        ];
        let own = ["a.txt.bak", "a.txt.r", "b.txt.mine", "ok.txt.mine", "mine"];
        for path in beside.iter().chain(&own) {
            changes.push(change(path, ChangeKind::Unversioned));
        }
        mark_beside(&mut changes);
        let found: Vec<_> = changes
            .iter()
            .filter(|c| c.kind == ChangeKind::BesideConflict)
            .map(|c| c.path.as_str())
            .collect();
        assert_eq!(found, beside);
    }

    #[test]
    fn copies_are_forgotten_after_a_month() {
        let temp = tempfile::tempdir().unwrap();
        let (kept, file) = (temp.path().join("kept"), temp.path().join("a.txt"));
        fs::write(&file, "text").unwrap();
        let first = keep(&kept, &file, None).unwrap();
        let second = keep(&kept, &file, None).unwrap();
        assert_ne!(first, second);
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
