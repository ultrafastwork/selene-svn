//! The history of an item: its revisions, what each changed, and those changes. It only
//! reads, and asks by URL, so nothing in the working copy can be in its way.

use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    io::BufReader,
    path::Path,
    thread,
};

use super::{
    Cancel, ChangeKind, Diff, SvnError, UpdateError,
    cli::{Place, SvnCli, read_limited, target},
    update::encode,
    xml,
};

/// An item in the repository whose history can be read, wherever it was before.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct LogSource {
    /// The URL of the repository.
    pub root: String,
    /// The path from there in revision `peg`, without a `/` at its ends.
    pub path: String,
    pub peg: u64,
    pub folder: bool,
}

/// One revision, in the few words of a list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Revision {
    pub number: u64,
    /// Empty, as is the date, when the server doesn't let this user see it.
    pub author: String,
    /// As Subversion writes it, such as `2026-12-24T23:32:25.798540Z`.
    pub date: String,
    pub message: String,
}

/// How a part of the history was read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LogPart {
    /// There are older revisions.
    pub more: bool,
    /// The item is gone from the newest revision, so this begins at the one it was
    /// asked for.
    pub gone: bool,
}

/// An item that a revision changed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Touched {
    /// The path from the repository's root, without the first `/`.
    pub path: String,
    pub kind: ChangeKind,
    /// The properties changed too.
    pub properties: bool,
    pub folder: bool,
    /// Where it was copied from, or moved.
    pub from: Option<Box<str>>,
    pub moved: bool,
    /// The path and revision of what it was before.
    pub old: Option<(Box<str>, u64)>,
}

impl Touched {
    pub fn file_name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or(&self.path)
    }

    /// The folder part of the path; empty at the top.
    pub fn parent(&self) -> &str {
        self.path.rsplit_once('/').map_or("", |(folder, _)| folder)
    }
}

/// What a revision changed, sorted by path.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TouchedItems {
    pub items: Vec<Touched>,
    /// Which of them the log is about, or what brought it along.
    pub own: Option<usize>,
}

impl LogSource {
    /// The item that `touched` is about, as it was in `revision` or just before it
    /// was deleted there.
    pub fn of(&self, touched: &Touched, revision: u64) -> LogSource {
        let (path, peg) = match (&touched.old, touched.kind) {
            (Some((path, peg)), ChangeKind::Deleted) => (path.to_string(), *peg),
            _ => (touched.path.clone(), revision),
        };
        LogSource {
            root: self.root.clone(),
            path,
            peg,
            folder: touched.folder,
        }
    }

    fn url(&self) -> String {
        url(&self.root, &self.path, self.peg)
    }
}

fn url(root: &str, path: &str, revision: u64) -> String {
    match path {
        "" => format!("{root}@{revision}"),
        path => format!("{root}/{}@{revision}", encode(path)),
    }
}

/// `path` with its `%20` and the like as the characters they stand for.
fn decode(path: &str) -> String {
    let mut bytes = Vec::with_capacity(path.len());
    let mut rest = path.as_bytes();
    while let [first, after @ ..] = rest {
        let code = (*first == b'%')
            .then(|| std::str::from_utf8(after.get(..2)?).ok())
            .flatten()
            .and_then(|code| u8::from_str_radix(code, 16).ok());
        bytes.push(code.unwrap_or(*first));
        rest = if code.is_some() { &after[2..] } else { after };
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Finds the item at `path`, a path from `root`, in the repository. `None` is one
/// without a history: it was never committed.
pub(super) fn source(
    svn: &SvnCli,
    root: &Path,
    path: &str,
    cancel: &Cancel,
) -> Result<Option<LogSource>, UpdateError> {
    // What is in a folder that was copied here says nothing about it; the folder does.
    let folders = path.match_indices('/').map(|(end, _)| &path[..end]);
    let mut args: Vec<OsString> = ["info", "--xml", "--non-interactive"]
        .map(Into::into)
        .into();
    args.extend(folders.chain([path]).map(|path| target(root, path)));
    let found = svn.run_in(Some(root), args, cancel, |out| {
        xml::places(BufReader::new(out))
    });
    let places = match found {
        Err(SvnError::Failed(text)) if text.contains("155010") => return Ok(None),
        found => found?,
    };
    let Some(item) = places.last() else {
        return Ok(None);
    };
    let copied = places
        .iter()
        .rev()
        .find_map(|place| Some((place, place.copied_from.as_ref()?)));
    let (url, peg) = match (copied, item.revision) {
        (Some((place, (from, revision))), _)
            if item.copied_from.is_some() || item.revision.is_some() =>
        {
            let rest = item.url.strip_prefix(&place.url).unwrap_or_default();
            (format!("{from}{rest}"), *revision)
        }
        (_, Some(revision)) => (item.url.clone(), revision),
        _ => return Ok(None),
    };
    let path = url.strip_prefix(&item.root).unwrap_or_default();
    Ok(Some(LogSource {
        root: item.root.clone(),
        path: decode(path.trim_matches('/')),
        peg,
        folder: item.folder,
    }))
}

/// Reads up to `limit` revisions of `source`, the newest first, and gives each to
/// `found` as it arrives. `after` is the oldest one that was read before.
pub(super) fn log(
    svn: &SvnCli,
    source: &LogSource,
    after: Option<u64>,
    limit: usize,
    cancel: &Cancel,
    found: &mut dyn FnMut(Revision),
) -> Result<LogPart, UpdateError> {
    let place = Place::Repository(&source.root);
    let from = |start: &str, found: &mut dyn FnMut(Revision)| {
        // One more says whether there are more. The one before is asked for again: the
        // item may not have existed in the revision below it, and that is an error.
        let skip = usize::from(after.is_some());
        let range = format!("{start}:1");
        let most = (limit + skip + 1).to_string();
        let url = source.url();
        let args = [
            "log",
            "--xml",
            "--non-interactive",
            "--revision",
            &range,
            "--limit",
            &most,
            &url,
        ];
        let mut given = skip;
        svn.ask(place, None, &args, cancel, |out| {
            let mut count = 0;
            xml::log(BufReader::new(out), &mut |revision| {
                count += 1;
                // Asked again after a sign-in, it gives none of them twice.
                if count > given && count <= skip + limit {
                    given = count;
                    found(revision);
                }
            })?;
            Ok(count > skip + limit)
        })
    };
    if let Some(after) = after {
        let more = from(&after.to_string(), found)?;
        return Ok(LogPart { more, gone: false });
    }
    match from("HEAD", found) {
        Ok(more) => Ok(LogPart { more, gone: false }),
        // The repository has no revisions.
        Err(SvnError::Failed(text)) if text.contains("E160006") && source.peg == 0 => {
            Ok(LogPart::default())
        }
        Err(SvnError::Failed(text)) if text.contains("E160013") || text.contains("E195012") => {
            let more = from(&source.peg.to_string(), found)?;
            Ok(LogPart { more, gone: true })
        }
        Err(error) => Err(error.into()),
    }
}

/// What `revision` of `source` changed.
pub(super) fn touched(
    svn: &SvnCli,
    source: &LogSource,
    revision: u64,
    cancel: &Cancel,
) -> Result<TouchedItems, UpdateError> {
    let number = revision.to_string();
    let url = source.url();
    let args = [
        "log",
        "--xml",
        "--verbose",
        "--quiet",
        "--non-interactive",
        "--revision",
        &number,
        &url,
    ];
    let place = Place::Repository(&source.root);
    let mut items = svn.ask(place, None, &args, cancel, |out| {
        xml::touched(BufReader::with_capacity(64 * 1024, out))
    })?;
    trace(&mut items, revision);
    let own = match items.as_slice() {
        [_] => Some(0),
        _ if source.folder => None,
        _ => {
            // It may have had another name then, which another file may have now.
            let args = [
                "info",
                "--xml",
                "--non-interactive",
                "--revision",
                &number,
                &url,
            ];
            let places = svn.ask(place, None, &args, cancel, |out| {
                xml::places(BufReader::new(out))
            })?;
            places.last().and_then(|place| {
                let path = place.url.strip_prefix(&place.root).unwrap_or_default();
                nearest(&items, &decode(path.trim_matches('/')))
            })
        }
    };
    Ok(TouchedItems { items, own })
}

/// The item at `path`, or else the folder that brought it along.
fn nearest(items: &[Touched], path: &str) -> Option<usize> {
    let mut path = path;
    loop {
        if let Ok(at) = items.binary_search_by(|item| item.path.as_str().cmp(path)) {
            return Some(at);
        }
        path = path.rsplit_once('/')?.0;
    }
}

/// Sorts `items`, and says what each was before `revision`.
fn trace(items: &mut [Touched], revision: u64) {
    items.sort_by(|a, b| a.path.cmp(&b.path));
    let deleted: Vec<Box<str>> = items
        .iter()
        .filter(|item| matches!(item.kind, ChangeKind::Deleted | ChangeKind::Replaced))
        .map(|item| item.path.as_str().into())
        .collect();
    // The folders that were copied, and from where.
    let mut copied: HashMap<String, (Box<str>, u64)> = HashMap::new();
    for item in items {
        let had_source = item.old.is_some();
        if let Some((from, _)) = &item.old {
            item.moved = deleted.binary_search(from).is_ok();
            item.from = Some(from.clone());
        } else if item.kind != ChangeKind::Added {
            let inside = item
                .path
                .rmatch_indices('/')
                .find_map(|(end, _)| Some((end, copied.get(&item.path[..end])?)));
            item.old = Some(match inside {
                Some((end, (from, at))) => (format!("{from}{}", &item.path[end..]).into(), *at),
                None => (item.path.as_str().into(), revision.saturating_sub(1)),
            });
        }
        if had_source && item.folder {
            copied.extend(item.old.clone().map(|old| (item.path.clone(), old)));
        }
    }
}

/// What `revision` did to `touched`.
pub(super) fn diff(
    svn: &SvnCli,
    source: &LogSource,
    revision: u64,
    touched: &Touched,
    cancel: &Cancel,
) -> Result<Diff, SvnError> {
    let place = Place::Repository(&source.root);
    let new = url(&source.root, &touched.path, revision);
    let old = touched
        .old
        .as_ref()
        .map(|(path, at)| url(&source.root, path, *at));
    let kind = touched.kind;
    if kind == ChangeKind::Properties
        && let Some(old) = &old
    {
        let args = [
            "--old".as_ref(),
            OsStr::new(old),
            "--new".as_ref(),
            OsStr::new(&new),
        ];
        return svn.property_diff(place, None, &args, cancel);
    }
    if touched.folder {
        let how = match touched {
            Touched { moved: true, .. } => "Moved",
            Touched { from: Some(_), .. } => "Copied",
            _ => kind.label(),
        };
        return Ok(Diff::Notice(format!("{how} folder")));
    }
    let read = |url: Option<&str>| match url {
        None => Ok(Vec::new()),
        Some(url) => {
            // The keywords would differ in every revision.
            let args = ["cat", "--non-interactive", "--ignore-keywords", url];
            svn.ask(place, None, &args, cancel, read_limited)
        }
    };
    let new = (kind != ChangeKind::Deleted).then_some(new);
    // Beside each other: with a server far away, each waits most of the time.
    let (old, new) = thread::scope(|scope| {
        let old = scope.spawn(|| read(old.as_deref()));
        let new = read(new.as_deref());
        let old = old.join();
        let lost = |_| Err(SvnError::Io("the text was lost".to_owned()));
        (old.unwrap_or_else(lost), new)
    });
    SvnCli::compare(kind, old, new)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(path: &str, kind: ChangeKind, folder: bool, from: Option<(&str, u64)>) -> Touched {
        Touched {
            path: path.to_owned(),
            kind,
            folder,
            old: from.map(|(path, at)| (path.into(), at)),
            ..Touched::default()
        }
    }

    #[test]
    fn what_was_there_before_is_found_through_copied_folders() {
        use ChangeKind::*;
        let mut items = [
            item("new/in/b.txt", Modified, false, None),
            item("new", Added, true, Some(("old", 5))),
            item("new/in", Added, true, Some(("else", 3))),
            item("new/c.txt", Deleted, false, None),
            item("new/d.txt", Added, false, None),
            item("newer.txt", Modified, false, None),
            item("old", Deleted, true, None),
        ];
        trace(&mut items, 9);
        let found: Vec<_> = items
            .iter()
            .map(|i| (i.path.as_str(), i.old.as_ref().map(|(p, at)| (&**p, *at))))
            .collect();
        assert_eq!(
            found,
            [
                ("new", Some(("old", 5))),
                ("new/c.txt", Some(("old/c.txt", 5))),
                ("new/d.txt", None),
                ("new/in", Some(("else", 3))),
                ("new/in/b.txt", Some(("else/b.txt", 3))),
                ("newer.txt", Some(("newer.txt", 8))),
                ("old", Some(("old", 8))),
            ]
        );
        assert!(items[0].moved && !items[3].moved);
        assert_eq!(nearest(&items, "new/in/other.txt"), Some(3));
        assert_eq!(nearest(&items, "else.txt"), None);
    }

    #[test]
    fn names_survive_a_url() {
        for name in ["a b/50% é@1.txt", "日本.txt", "%zz", "%"] {
            assert_eq!(decode(&encode(name)), name);
        }
        assert_eq!(decode("100%"), "100%");
    }
}
