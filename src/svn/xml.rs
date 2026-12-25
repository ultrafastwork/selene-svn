//! Reading `svn --xml` output as a stream.

use std::{
    collections::HashMap,
    io::BufRead,
    path::{Path, PathBuf},
};

use quick_xml::{
    XmlVersion,
    events::{BytesRef, BytesStart, Event},
    reader::Reader,
};

use super::{
    Change, ChangeKind, Held, Lock, Revision, Status, SvnError, Touched, WorkingCopy,
    conflict::Recorded,
};

fn bad(error: impl std::fmt::Display) -> SvnError {
    SvnError::BadOutput(error.to_string())
}

fn attribute(tag: &BytesStart<'_>, name: &str) -> Result<Option<String>, SvnError> {
    match tag.try_get_attribute(name).map_err(bad)? {
        Some(value) => {
            let value = value
                .normalized_value(XmlVersion::Implicit1_0)
                .map_err(bad)?;
            Ok(Some(value.into_owned()))
        }
        None => Ok(None),
    }
}

/// Takes a `<lock>` together from the events in it.
#[derive(Default)]
struct LockReader {
    lock: Option<Lock>,
    text: String,
}

impl LockReader {
    /// Gives the lock at its end.
    fn read(&mut self, event: &Event<'_>) -> Result<Option<Lock>, SvnError> {
        if let Event::Start(tag) = event
            && tag.name().as_ref() == "lock"
        {
            self.lock = Some(Lock::default());
        }
        let Some(lock) = &mut self.lock else {
            return Ok(None);
        };
        match event {
            Event::Start(_) => self.text.clear(),
            // `svn` ends its lines with CR LF.
            Event::Text(part) => self.text.extend(part.chars().filter(|c| *c != '\r')),
            Event::GeneralRef(entity) => resolve_entity(entity, &mut self.text)?,
            Event::End(tag) => {
                let text = std::mem::take(&mut self.text);
                match tag.name().as_ref() {
                    "token" => lock.token = text,
                    "owner" => lock.owner = text,
                    "comment" => lock.comment = text.trim().to_owned(),
                    "created" => lock.created = text,
                    "lock" => return Ok(self.lock.take()),
                    _ => {}
                }
            }
            _ => {}
        }
        Ok(None)
    }
}

/// Reads `svn status --xml`, keeping only what changed and what is locked.
pub fn status(input: impl BufRead, root: &Path) -> Result<Status, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut changes = Vec::new();
    let (mut locked, mut held, mut lock) = (false, Vec::new(), LockReader::default());
    let mut path = None::<String>;
    let mut target = String::new();
    let mut finished = false;
    loop {
        let event = reader.read_event_into(&mut buffer).map_err(bad)?;
        if let Some(lock) = lock.read(&event)?
            && let Some(path) = &path
        {
            held.push(Held {
                path: relative(path, root),
                lock,
            });
        }
        match event {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "target" => {
                    target = relative(&attribute(&tag, "path")?.unwrap_or_default(), root);
                }
                "entry" => path = attribute(&tag, "path")?,
                "wc-status" => {
                    locked = locked || attribute(&tag, "wc-locked")?.as_deref() == Some("true");
                    if let Some(path) = &path
                        && let Some(mut change) = change(&tag, path, root)?
                    {
                        for half in [&mut change.moved_from, &mut change.moved_to] {
                            *half = half.take().map(|path| outside(path, &target));
                        }
                        changes.push(change);
                    }
                }
                _ => {}
            },
            Event::End(tag) if tag.name().as_ref() == "status" => finished = true,
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    if !finished {
        return Err(bad("the status list ended early"));
    }
    changes.sort_by(|a, b| a.path.cmp(&b.path));
    held.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Status {
        changes,
        locked,
        held,
    })
}

/// The state of each item in `svn status --verbose --xml`, and whether it is locked here.
pub fn states(
    input: impl BufRead,
    root: &Path,
) -> Result<HashMap<String, (String, bool)>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let (mut found, mut path) = (HashMap::<String, (String, bool)>::new(), String::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "entry" => path = relative(&attribute(&tag, "path")?.unwrap_or_default(), root),
                "wc-status" => {
                    let item = attribute(&tag, "item")?.unwrap_or_default();
                    found.insert(path.clone(), (item, false));
                }
                "lock" => {
                    if let Some((_, locked)) = found.get_mut(&path) {
                        *locked = true;
                    }
                }
                _ => {}
            },
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

/// The paths in `svn status --xml` whose state `keep` accepts, sorted.
pub fn paths(
    input: impl BufRead,
    root: &Path,
    keep: fn(&str) -> bool,
) -> Result<Vec<String>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let (mut path, mut found) = (String::new(), Vec::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "entry" => path = attribute(&tag, "path")?.unwrap_or_default(),
                "wc-status" if keep(&attribute(&tag, "item")?.unwrap_or_default()) => {
                    found.push(relative(&path, root));
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    found.sort();
    Ok(found)
}

/// What `svn info` says about an item that is not simply there.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct About {
    pub folder: bool,
    /// The URL and revision it was copied from.
    pub copied_from: Option<(String, String)>,
}

/// Reads `svn info --xml` of several paths.
pub fn about(input: impl BufRead, root: &Path) -> Result<HashMap<String, About>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found = HashMap::new();
    let (mut path, mut about) = (String::new(), About::default());
    let (mut text, mut url) = (String::new(), String::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => {
                text.clear();
                if tag.name().as_ref() == "entry" {
                    path = relative(&attribute(&tag, "path")?.unwrap_or_default(), root);
                    about.folder = attribute(&tag, "kind")?.as_deref() == Some("dir");
                }
            }
            Event::Text(part) => text.push_str(&part),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) => match tag.name().as_ref() {
                "copy-from-url" => url = std::mem::take(&mut text),
                "copy-from-rev" => {
                    about.copied_from = Some((std::mem::take(&mut url), std::mem::take(&mut text)));
                }
                "entry" => {
                    found.insert(std::mem::take(&mut path), std::mem::take(&mut about));
                }
                _ => {}
            },
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

/// The names and values of an item's properties, sorted by name.
pub type Properties = Vec<(String, Vec<u8>)>;

/// Reads `svn proplist --verbose --xml`, by path. Items without any are left out.
pub fn properties(
    input: impl BufRead,
    root: &Path,
) -> Result<HashMap<String, Properties>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found: HashMap<String, Properties> = HashMap::new();
    let (mut path, mut name) = (String::new(), String::new());
    let (mut text, mut encoded) = (String::new(), false);
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => match tag.name().as_ref() {
                "target" => path = relative(&attribute(&tag, "path")?.unwrap_or_default(), root),
                "property" | "inherited_property" => {
                    name = attribute(&tag, "name")?.unwrap_or_default();
                    encoded = attribute(&tag, "encoding")?.is_some();
                    text.clear();
                }
                _ => {}
            },
            // `svn` ends its lines with CR LF. A CR of the value itself is an entity.
            Event::Text(part) => text.extend(part.chars().filter(|c| *c != '\r')),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) if matches!(tag.name().as_ref(), "property" | "inherited_property") => {
                let value = match encoded {
                    true => base64(&text).ok_or_else(|| bad("a property can't be read"))?,
                    false => std::mem::take(&mut text).into_bytes(),
                };
                let of = found.entry(path.clone()).or_default();
                of.push((std::mem::take(&mut name), value));
                of.sort();
            }
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let (mut bits, mut count) = (0u32, 0);
    let mut out = Vec::with_capacity(text.len() / 4 * 3);
    for byte in text.bytes().filter(|b| !b.is_ascii_whitespace()) {
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            _ => return None,
        };
        bits = bits << 6 | u32::from(value);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push((bits >> count) as u8);
        }
    }
    Some(out)
}

/// What `svn status --show-updates` says.
pub struct Updates {
    pub revision: u64,
    /// The local changes, sorted by path.
    pub locals: Vec<Change>,
    /// What the server changed, sorted by path, and the revision each item has here.
    /// A folder is among them, as modified, when anything in it is.
    pub items: Vec<(Change, u64)>,
    /// What is locked: here, and on the server.
    pub locks: Vec<(String, Option<Lock>, Option<Lock>)>,
    pub externals: bool,
}

/// Reads `svn status --show-updates --xml`.
pub fn updates(input: impl BufRead, root: &Path) -> Result<Updates, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let (mut path, mut base) = (String::new(), 0);
    let (mut locals, mut items) = (Vec::new(), Vec::new());
    let (mut revision, mut externals) = (None, false);
    let (mut lock, mut here, mut on_server) = (LockReader::default(), None, false);
    let mut locks = Vec::new();
    let number = |tag: &BytesStart<'_>| {
        Ok::<_, SvnError>(attribute(tag, "revision")?.and_then(|r| r.parse().ok()))
    };
    loop {
        let event = reader.read_event_into(&mut buffer).map_err(bad)?;
        match lock.read(&event)? {
            Some(lock) if on_server => {
                locks.push((relative(&path, root), here.take(), Some(lock)));
            }
            Some(lock) => here = Some(lock),
            None => {}
        }
        match event {
            Event::End(tag) if tag.name().as_ref() == "entry" => {
                if let Some(here) = here.take() {
                    locks.push((relative(&path, root), Some(here), None));
                }
                on_server = false;
            }
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "entry" => path = attribute(&tag, "path")?.unwrap_or_default(),
                "wc-status" => {
                    base = number(&tag)?.unwrap_or(0);
                    externals |= attribute(&tag, "item")?.as_deref() == Some("external");
                    locals.extend(change(&tag, &path, root)?);
                }
                "repos-status" => {
                    on_server = true;
                    if let Some(change) = change(&tag, &path, root)? {
                        items.push((change, base));
                    }
                }
                "against" => revision = number(&tag)?,
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    locals.sort_by(|a, b| a.path.cmp(&b.path));
    items.sort_by(|a, b| a.0.path.cmp(&b.0.path));
    locks.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(Updates {
        locks,
        revision: revision.ok_or_else(|| bad("the list of updates ended early"))?,
        locals,
        items,
        externals,
    })
}

fn change(tag: &BytesStart<'_>, path: &str, root: &Path) -> Result<Option<Change>, SvnError> {
    let is = |name, value: &str| Ok::<_, SvnError>(attribute(tag, name)?.as_deref() == Some(value));
    let item = attribute(tag, "item")?.unwrap_or_default();
    let props = attribute(tag, "props")?.unwrap_or_default();
    let properties = matches!(props.as_str(), "modified" | "conflicted");
    let kind = if is("tree-conflicted", "true")? || item == "conflicted" || props == "conflicted" {
        ChangeKind::Conflicted
    } else {
        match item.as_str() {
            "modified" | "merged" => ChangeKind::Modified,
            "added" => ChangeKind::Added,
            "deleted" => ChangeKind::Deleted,
            "replaced" => ChangeKind::Replaced,
            "unversioned" => ChangeKind::Unversioned,
            "missing" => ChangeKind::Missing,
            "incomplete" => ChangeKind::Incomplete,
            "obstructed" => ChangeKind::Obstructed,
            "normal" | "none" if properties => ChangeKind::Properties,
            _ => return Ok(None),
        }
    };
    let moved = |name| {
        Ok::<_, SvnError>(attribute(tag, name)?.map(|path| relative(&path, root).into_boxed_str()))
    };
    Ok(Some(Change {
        path: relative(path, root),
        kind,
        properties,
        copied: is("copied", "true")?,
        moved_from: moved("moved-from")?,
        moved_to: moved("moved-to")?,
    }))
}

/// `svn` gives the other half of a move from the target it was asked about, even when
/// that is a file, if it is outside of it: `../b` for what is beside the target `a`.
fn outside(path: Box<str>, target: &str) -> Box<str> {
    if target == "." || !path.starts_with("../") {
        return path;
    }
    let mut parts: Vec<&str> = target.split('/').collect();
    for part in path.split('/') {
        match part {
            ".." if parts.last().is_some_and(|last| *last != "..") => drop(parts.pop()),
            part => parts.push(part),
        }
    }
    parts.join("/").into()
}

/// `path` from `root`, as [`Change::path`] holds it.
fn relative(path: &str, root: &Path) -> String {
    let relative = Path::new(path)
        .strip_prefix(root)
        .unwrap_or(Path::new(path));
    let relative = relative.to_string_lossy().replace('\\', "/");
    if relative.is_empty() {
        ".".to_owned()
    } else {
        relative
    }
}

fn resolve_entity(entity: &BytesRef<'_>, text: &mut String) -> Result<(), SvnError> {
    if let Some(c) = entity.resolve_char_ref().map_err(bad)? {
        text.push(c);
    } else {
        let value = quick_xml::escape::resolve_predefined_entity(entity)
            .ok_or_else(|| bad(format!("unknown entity {}", &**entity)))?;
        text.push_str(value);
    }
    Ok(())
}

/// Reads what `svn info --xml` of one path says about its conflicts. It can name the
/// same one twice.
pub fn conflict(input: impl BufRead) -> Result<Recorded, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found = Recorded::default();
    let mut text = String::new();
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) | Event::Empty(tag) => {
                text.clear();
                match tag.name().as_ref() {
                    "conflict" => match attribute(&tag, "type")?.as_deref() {
                        Some("property") => found.property = true,
                        _ => found.text = true,
                    },
                    "tree-conflict" => {
                        let action = attribute(&tag, "action")?.unwrap_or_default();
                        let reason = attribute(&tag, "reason")?.unwrap_or_default();
                        found.tree = Some(story(&reason, &action));
                    }
                    "version" if attribute(&tag, "side")?.as_deref() == Some("source-right") => {
                        found.revision = attribute(&tag, "revision")?.and_then(|r| r.parse().ok());
                    }
                    _ => {}
                }
            }
            Event::Text(part) => text.push_str(&part),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) => {
                let path = || Some(PathBuf::from(&text));
                match tag.name().as_ref() {
                    "prev-base-file" => found.base = path(),
                    "prev-wc-file" => found.mine = path(),
                    "cur-base-file" => found.theirs = path(),
                    _ => {}
                }
            }
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

/// What two people did to one item, in words.
fn story(reason: &str, action: &str) -> String {
    let here = match reason {
        "edit" => "You changed this",
        "delete" => "You deleted this",
        "missing" => "This is missing here",
        "obstructed" => "Something else is in the place of this",
        "unversioned" => "An unversioned item is in the place of this",
        "add" => "You added this",
        "replace" => "You replaced this",
        "moved-away" => "You moved this away",
        "moved-here" => "You moved something here",
        _ => "This was changed here",
    };
    let there = match action {
        "edit" => "someone else changed it",
        "delete" => "someone else deleted or moved it",
        "add" => "someone else added one with the same name",
        "replace" => "someone else replaced it",
        _ => "someone else changed it too",
    };
    format!("{here}, and {there}.")
}

/// Where an item is in the repository.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Place {
    pub url: String,
    pub root: String,
    /// `None` for an item that was never committed.
    pub revision: Option<u64>,
    pub folder: bool,
    /// The URL and revision it was copied from.
    pub copied_from: Option<(String, u64)>,
}

/// Reads `svn info --xml` of several items, in the order they were asked for.
pub fn places(input: impl BufRead) -> Result<Vec<Place>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found = Vec::new();
    let (mut place, mut text, mut from) = (Place::default(), String::new(), String::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => {
                text.clear();
                if tag.name().as_ref() == "entry" {
                    place.revision = attribute(&tag, "revision")?.and_then(|r| r.parse().ok());
                    place.folder = attribute(&tag, "kind")?.as_deref() == Some("dir");
                }
            }
            Event::Text(part) => text.push_str(&part),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) => match tag.name().as_ref() {
                "url" => place.url = std::mem::take(&mut text),
                "root" => place.root = std::mem::take(&mut text),
                "copy-from-url" => from = std::mem::take(&mut text),
                "copy-from-rev" => {
                    let revision = text.trim().parse().ok();
                    place.copied_from = revision.map(|r| (std::mem::take(&mut from), r));
                }
                "entry" => found.push(std::mem::take(&mut place)),
                _ => {}
            },
            Event::Eof => return Ok(found),
            _ => {}
        }
        buffer.clear();
    }
}

/// Reads `svn log --xml`, and gives each revision to `found` as it arrives.
pub fn log(input: impl BufRead, found: &mut dyn FnMut(Revision)) -> Result<(), SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let (mut revision, mut text) = (Revision::default(), String::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => {
                text.clear();
                if tag.name().as_ref() == "logentry" {
                    let number = attribute(&tag, "revision")?.and_then(|r| r.parse().ok());
                    revision.number = number.ok_or_else(|| bad("a revision has no number"))?;
                }
            }
            // `svn` ends its lines with CR LF.
            Event::Text(part) => text.extend(part.chars().filter(|c| *c != '\r')),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) => match tag.name().as_ref() {
                "author" => revision.author = std::mem::take(&mut text),
                "date" => revision.date = std::mem::take(&mut text),
                "msg" => revision.message = std::mem::take(&mut text).trim().to_owned(),
                "logentry" => found(std::mem::take(&mut revision)),
                "log" => return Ok(()),
                _ => {}
            },
            Event::Eof => return Err(bad("the log ended early")),
            _ => {}
        }
        buffer.clear();
    }
}

/// Reads the paths of `svn log --verbose --xml`. What one was copied from is in
/// [`Touched::old`].
pub fn touched(input: impl BufRead) -> Result<Vec<Touched>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found = Vec::new();
    let (mut item, mut text) = (Touched::default(), String::new());
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => {
                text.clear();
                if tag.name().as_ref() == "path" {
                    let is = |name| Ok::<_, SvnError>(attribute(&tag, name)?.map(|v| v == "true"));
                    item.properties = is("prop-mods")? == Some(true);
                    item.kind = match attribute(&tag, "action")?.as_deref() {
                        Some("A") => ChangeKind::Added,
                        Some("D") => ChangeKind::Deleted,
                        Some("R") => ChangeKind::Replaced,
                        // Old servers don't say what was modified.
                        _ if item.properties && is("text-mods")? == Some(false) => {
                            ChangeKind::Properties
                        }
                        _ => ChangeKind::Modified,
                    };
                    item.folder = attribute(&tag, "kind")?.as_deref() == Some("dir");
                    let from = attribute(&tag, "copyfrom-path")?;
                    let at = attribute(&tag, "copyfrom-rev")?.and_then(|r| r.parse().ok());
                    item.old = from
                        .zip(at)
                        .map(|(path, at)| (path.trim_start_matches('/').into(), at));
                }
            }
            Event::Text(part) => text.push_str(&part),
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,
            Event::End(tag) => match tag.name().as_ref() {
                "path" => {
                    item.path = text.trim_start_matches('/').to_owned();
                    found.push(std::mem::take(&mut item));
                }
                "log" => return Ok(found),
                _ => {}
            },
            Event::Eof => return Err(bad("the list of paths ended early")),
            _ => {}
        }
        buffer.clear();
    }
}

/// Reads `svn info --xml` of one path.
pub fn info(input: impl BufRead, path: &Path) -> Result<WorkingCopy, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut found = WorkingCopy {
        path: PathBuf::from(path),
        ..WorkingCopy::default()
    };
    let mut text = String::new();
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) => {
                text.clear();
                if tag.name().as_ref() == "entry" {
                    found.revision = attribute(&tag, "revision")?.unwrap_or_default();
                }
            }
            Event::Text(part) => text.push_str(&part),
            // Entities such as `&amp;` arrive as events of their own.
            Event::GeneralRef(entity) => resolve_entity(&entity, &mut text)?,

            Event::End(tag) => match tag.name().as_ref() {
                "url" => found.url = std::mem::take(&mut text),
                "relative-url" => found.relative_url = std::mem::take(&mut text),
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
        buffer.clear();
    }
    if found.url.is_empty() {
        return Err(bad("the working copy has no URL"));
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = "wc";

    fn entry(path: &str, attributes: &str) -> String {
        format!(r#"<entry path="{path}"><wc-status {attributes}/></entry>"#)
    }

    fn read(entries: &str) -> Vec<Change> {
        let xml = format!(
            r#"<?xml version="1.0"?><status><target path="wc">{entries}</target></status>"#
        );
        status(xml.as_bytes(), Path::new(ROOT)).unwrap().changes
    }

    #[test]
    fn keeps_only_changes_sorted_by_path() {
        let entries = [
            entry("wc/z.txt", r#"item="modified" props="none""#),
            entry("wc/same.txt", r#"item="normal" props="none""#),
            entry("wc/lib", r#"item="external" props="none""#),
            entry("wc/a.txt", r#"item="unversioned" props="none""#),
            entry("wc", r#"item="normal" props="modified""#),
        ]
        .concat();
        let found: Vec<_> = read(&entries)
            .into_iter()
            .map(|c| (c.path, c.kind))
            .collect();
        assert_eq!(
            found,
            [
                (".".to_owned(), ChangeKind::Properties),
                ("a.txt".to_owned(), ChangeKind::Unversioned),
                ("z.txt".to_owned(), ChangeKind::Modified),
            ]
        );
    }

    #[test]
    fn reads_flags_and_escaped_paths() {
        let entries = [
            entry(
                "wc/a &amp; b.txt",
                r#"item="added" props="modified" copied="true""#,
            ),
            entry(
                "wc/tree",
                r#"item="normal" props="none" tree-conflicted="true""#,
            ),
            entry(
                "wc/was.txt",
                r#"item="deleted" props="none" moved-to="wc/in/is.txt""#,
            ),
            entry("wc/half", r#"item="incomplete" props="none""#),
        ]
        .concat();
        let found = read(&entries);
        assert_eq!(found[0].path, "a & b.txt");
        assert!(found[0].copied && found[0].properties);
        // An interrupted update is not a deletion.
        assert_eq!(found[1].kind, ChangeKind::Incomplete);
        assert!(!found[1].kind.can_commit());
        assert_eq!(found[2].kind, ChangeKind::Conflicted);
        assert_eq!(found[3].moved_to.as_deref(), Some("in/is.txt"));
    }

    #[test]
    fn a_truncated_list_is_an_error() {
        let xml = r#"<status><target path="wc"><entry path="wc/a"><wc-status item="modified" props="none"/></entry>"#;
        assert!(matches!(
            status(xml.as_bytes(), Path::new(ROOT)),
            Err(SvnError::BadOutput(_))
        ));
    }

    const LOCK: &str = "<lock>\r\n<token>opaque:1</token><owner>ana</owner>\r\n<comment>two\r\nlines &amp; more</comment><created>2026-01-02T03:04:05.000000Z</created></lock>";

    #[test]
    fn locks_are_read_with_the_changes() {
        let xml = format!(
            r#"<status><target path="."><entry path="a.txt"><wc-status item="normal" props="none">{LOCK}</wc-status></entry>
            <entry path="."><wc-status item="normal" props="none" wc-locked="true"/></entry></target></status>"#
        );
        let found = status(xml.as_bytes(), Path::new(ROOT)).unwrap();
        assert!(found.changes.is_empty() && found.locked);
        assert_eq!(found.held[0].path, "a.txt");
        let lock = &found.held[0].lock;
        assert_eq!((&*lock.owner, &*lock.token), ("ana", "opaque:1"));
        assert_eq!(lock.comment, "two\nlines & more");
        let states = states(xml.as_bytes(), Path::new(ROOT)).unwrap();
        assert_eq!(states["a.txt"], ("normal".to_owned(), true));
    }

    #[test]
    fn locks_here_and_on_the_server_are_told_apart() {
        let here =
            format!(r#"<wc-status item="normal" props="none" revision="1">{LOCK}</wc-status>"#);
        let there = format!(r#"<repos-status item="none" props="none">{LOCK}</repos-status>"#);
        let free = r#"<wc-status item="normal" props="none" revision="1"/>"#;
        let xml = format!(
            r#"<status><target path="."><entry path="broken">{here}</entry><entry path="mine">{here}{there}</entry>
            <entry path="other">{free}{there}</entry><against revision="3"/></target></status>"#
        );
        let found = updates(xml.as_bytes(), Path::new(ROOT)).unwrap();
        let found: Vec<_> = found
            .locks
            .iter()
            .map(|(path, here, there)| (path.as_str(), here.is_some(), there.is_some()))
            .collect();
        assert_eq!(
            found,
            [
                ("broken", true, false),
                ("mine", true, true),
                ("other", false, true)
            ]
        );
    }

    #[test]
    fn a_moves_other_half_is_found_from_the_target() {
        let from = |path: &str, target| outside(path.into(), target).into_string();
        assert_eq!(from("../../moved.txt", "d/1.txt"), "moved.txt");
        assert_eq!(from("../d/1.txt", "moved.txt"), "d/1.txt");
        assert_eq!(from("d/2.txt", "d"), "d/2.txt");
        // Outside the opened folder.
        assert_eq!(from("../x", "."), "../x");
        assert_eq!(from("../../x", "a"), "../x");
    }

    #[test]
    fn property_values_keep_their_bytes() {
        let xml = "<properties>\r\n<target path=\"wc/a\">\r\n<property name=\"p\">a&#13;\r\nb&amp;\r\n</property>\r\n<property name=\"b\" encoding=\"base64\">AAH/\r\n</property><property name=\"e\"></property></target></properties>";
        let found = properties(xml.as_bytes(), Path::new(ROOT)).unwrap();
        let of = |name: &str, value: &[u8]| (name.to_owned(), value.to_vec());
        assert_eq!(
            found["a"],
            [of("b", &[0, 1, 255]), of("e", b""), of("p", b"a\r\nb&\n")]
        );
        assert_eq!(base64("aGk="), Some(b"hi".to_vec()));
        assert_eq!(base64("?"), None);
    }

    #[test]
    fn info_joins_entities_in_text() {
        let xml = r#"<info><entry kind="dir" path="." revision="42"><url>https://h/a&amp;b&#38;c</url>
            <relative-url>^/trunk</relative-url><commit revision="40"/></entry></info>"#;
        let found = info(xml.as_bytes(), Path::new(ROOT)).unwrap();
        assert_eq!(found.url, "https://h/a&b&c");
        assert_eq!(found.relative_url, "^/trunk");
        assert_eq!(found.revision, "42");
    }
}
