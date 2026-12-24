//! Reading `svn --xml` output as a stream.

use std::{
    io::BufRead,
    path::{Path, PathBuf},
};

use quick_xml::{
    XmlVersion,
    events::{BytesRef, BytesStart, Event},
    reader::Reader,
};

use super::{Change, ChangeKind, SvnError, WorkingCopy, conflict::Recorded};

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

/// Reads `svn status --xml`, keeping only what changed.
pub fn status(input: impl BufRead, root: &Path) -> Result<Vec<Change>, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let mut changes = Vec::new();
    let mut path = None;
    let mut finished = false;
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "entry" => path = attribute(&tag, "path")?,
                "wc-status" => {
                    if let Some(path) = path.take()
                        && let Some(change) = change(&tag, &path, root)?
                    {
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
    Ok(changes)
}

/// What `svn status --show-updates` says.
pub struct Updates {
    pub revision: u64,
    /// The local changes, sorted by path.
    pub locals: Vec<Change>,
    /// What the server changed, sorted by path, and the revision each item has here.
    /// A folder is among them, as modified, when anything in it is.
    pub items: Vec<(Change, u64)>,
    pub externals: bool,
}

/// Reads `svn status --show-updates --xml`.
pub fn updates(input: impl BufRead, root: &Path) -> Result<Updates, SvnError> {
    let mut reader = Reader::from_reader(input);
    let mut buffer = Vec::new();
    let (mut path, mut base) = (String::new(), 0);
    let (mut locals, mut items) = (Vec::new(), Vec::new());
    let (mut revision, mut externals) = (None, false);
    let number = |tag: &BytesStart<'_>| {
        Ok::<_, SvnError>(attribute(tag, "revision")?.and_then(|r| r.parse().ok()))
    };
    loop {
        match reader.read_event_into(&mut buffer).map_err(bad)? {
            Event::Start(tag) | Event::Empty(tag) => match tag.name().as_ref() {
                "entry" => path = attribute(&tag, "path")?.unwrap_or_default(),
                "wc-status" => {
                    base = number(&tag)?.unwrap_or(0);
                    externals |= attribute(&tag, "item")?.as_deref() == Some("external");
                    locals.extend(change(&tag, &path, root)?);
                }
                "repos-status" => {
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
    Ok(Updates {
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
        status(xml.as_bytes(), Path::new(ROOT)).unwrap()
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
