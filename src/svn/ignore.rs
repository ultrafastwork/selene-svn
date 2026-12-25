//! The rules for what Subversion leaves out of the list of changes.

use std::{
    collections::HashMap,
    ffi::OsString,
    io::{self, BufReader},
    path::Path,
};

use super::{
    Cancel, Change, ChangeKind, RevertError, RevertProblem, SvnCli, SvnError,
    cli::target,
    commit,
    lock::{found, from_here},
    xml,
};

/// The rules for what is in one folder.
const HERE: &str = "svn:ignore";
/// The rules for a folder and everything below it.
const BELOW: &str = "svn:global-ignores";

/// What to ignore, for one unversioned item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reach {
    Item,
    /// All with its extension in its folder.
    Extension,
    /// All with its extension in its folder and below.
    Below,
}

/// One line of a property on a folder.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Rule {
    /// The folder with the property; `.` is the top.
    pub folder: String,
    /// It also counts for the folders in the folder.
    pub below: bool,
    pub pattern: String,
}

/// Why an item is ignored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    Rule(Rule),
    /// A rule on a folder above the one that is open.
    Above(String),
    /// The Subversion settings of this computer.
    Settings,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub path: String,
    pub reason: Reason,
}

/// A property that was changed, and what it takes to undo that.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleChange {
    pub rule: Rule,
    /// Whether the rule was added, and not removed.
    pub added: bool,
    before: Option<Vec<u8>>,
    after: Option<Vec<u8>>,
}

impl Rule {
    /// The rule that ignores the item of `change`, if there is one with that reach.
    pub fn new(change: &Change, reach: Reach, is_folder: bool) -> Option<Rule> {
        let name = change.file_name();
        let pattern = match reach {
            Reach::Item => exact(name),
            // A folder has no extension, whatever its name is.
            _ if is_folder => return None,
            _ => match name.rsplit_once('.') {
                Some((start, end)) if !start.is_empty() && !end.is_empty() => {
                    format!("*.{}", exact(end))
                }
                _ => return None,
            },
        };
        Some(Rule {
            folder: match change.folder() {
                "" => ".".to_owned(),
                folder => folder.to_owned(),
            },
            below: reach == Reach::Below,
            pattern,
        })
    }

    pub fn property(&self) -> &'static str {
        if self.below { BELOW } else { HERE }
    }

    /// Whether this hides the unversioned item at `path`.
    pub fn hides(&self, path: &str) -> bool {
        let (folder, name) = path.rsplit_once('/').unwrap_or((".", path));
        let is_there = folder == self.folder || (self.below && super::is_in(folder, &self.folder));
        is_there && matches(&self.pattern, name)
    }

    /// Which of `changes` this hides.
    pub fn hidden<'a>(&self, changes: &'a [Change]) -> Vec<&'a Change> {
        let changes = changes.iter();
        changes
            .filter(|c| c.kind == ChangeKind::Unversioned && self.hides(&c.path))
            .collect()
    }
}

/// `name` as a pattern that only matches itself.
fn exact(name: &str) -> String {
    let mut pattern = String::with_capacity(name.len());
    for c in name.chars() {
        if matches!(c, '[' | ']' | '*' | '?' | '\\') {
            pattern.push('\\');
        }
        pattern.push(c);
    }
    pattern
}

/// Whether `name` fits `pattern`, as Subversion finds it: upper and lower case differ.
fn matches(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    let (mut p, mut n) = (0, 0);
    // Where the last `*` was, and how much of the name it takes.
    let mut star = None;
    while n < name.len() {
        if pattern.get(p) == Some(&'*') {
            star = Some((p + 1, n));
            p += 1;
            continue;
        }
        if let Some(length) = one(&pattern[p..], name[n]) {
            p += length;
            n += 1;
            continue;
        }
        let Some((after, taken)) = star else {
            return false;
        };
        star = Some((after, taken + 1));
        (p, n) = (after, taken + 1);
    }
    pattern[p..].iter().all(|c| *c == '*')
}

/// Whether the start of `pattern` fits the character `c`, and how long that start is.
fn one(pattern: &[char], c: char) -> Option<usize> {
    match pattern.first()? {
        '?' => Some(1),
        '\\' if pattern.len() > 1 => (pattern[1] == c).then_some(2),
        '[' => {
            let mut at = 1;
            let not = matches!(pattern.get(1), Some('!' | '^'));
            at += usize::from(not);
            let (first, mut found) = (at, false);
            loop {
                let mut low = *pattern.get(at)?;
                if low == ']' && at > first {
                    break;
                }
                if low == '\\' {
                    at += 1;
                    low = *pattern.get(at)?;
                }
                let mut high = low;
                if pattern.get(at + 1) == Some(&'-')
                    && pattern.get(at + 2).is_some_and(|c| *c != ']')
                {
                    at += 2;
                    high = pattern[at];
                    if high == '\\' {
                        at += 1;
                        high = *pattern.get(at)?;
                    }
                }
                found |= (low..=high).contains(&c);
                at += 1;
            }
            (found != not).then_some(at + 1)
        }
        other => (*other == c).then_some(1),
    }
}

/// The rules in a value, as Subversion takes it apart.
fn lines(value: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(value);
    let lines = text.split(['\n', '\r']).filter(|line| !line.is_empty());
    lines.map(str::to_owned).collect()
}

/// `value` with one more rule. What was there stays exactly as it was.
fn with(value: Option<&[u8]>, pattern: &str) -> Vec<u8> {
    let mut value = value.unwrap_or_default().to_vec();
    if value.last().is_some_and(|last| *last != b'\n') {
        value.push(b'\n');
    }
    value.extend_from_slice(pattern.as_bytes());
    value.push(b'\n');
    value
}

/// `value` without a rule. Everything else stays exactly as it was.
fn without(value: &[u8], pattern: &str) -> Vec<u8> {
    let kept = value
        .split_inclusive(|byte| *byte == b'\n')
        .filter(|line| line.strip_suffix(b"\n").unwrap_or(line) != pattern.as_bytes());
    kept.flatten().copied().collect()
}

fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// The whole value of a property of `folder`. `svn propget --xml` is the one way to get
/// it with every character.
fn read(
    svn: &SvnCli,
    root: &Path,
    folder: &str,
    name: &str,
) -> Result<Option<Vec<u8>>, RevertError> {
    let mut args = words(&["propget", "--xml", "--non-interactive", name]);
    args.push(target(root, folder));
    let found = svn.run_in(Some(root), args, &Cancel::default(), |out| {
        xml::properties(BufReader::new(out), root)
    });
    match found {
        Ok(found) => Ok(found
            .into_values()
            .next()
            .and_then(|mut values| values.pop())
            .map(|(_, value)| value)),
        Err(SvnError::Failed(text)) if text.contains("200017") => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

fn failed(error: SvnError) -> RevertError {
    match RevertError::from(error) {
        error if error.problem == RevertProblem::WorkingCopyLocked => error,
        error => RevertError {
            problem: RevertProblem::RuleFailed,
            ..error
        },
    }
}

fn write(
    svn: &SvnCli,
    root: &Path,
    folder: &str,
    name: &str,
    value: Option<&[u8]>,
) -> Result<(), RevertError> {
    let not_named = |error: commit::CommitError| {
        RevertError::new(
            RevertProblem::RuleFailed,
            format!(
                "svn can't read the name {} with your Windows language settings.",
                error.detail
            ),
        )
    };
    let place = Change {
        path: folder.to_owned(),
        ..Change::default()
    };
    commit::targets(root, &[&place]).map_err(not_named)?;
    // The file has to be there until `svn` has read it.
    let mut _file = None;
    let mut args = match value {
        None => words(&["propdel", "--quiet", "--non-interactive", name]),
        Some(value) => {
            let file =
                commit::file(value).map_err(|e| RevertError::new(RevertProblem::RuleFailed, e))?;
            let mut args = words(&["propset", "--quiet", "--non-interactive", name]);
            args.extend(words(&["--encoding", "UTF-8", "--file"]));
            args.push(commit::option(file.path()).map_err(not_named)?.into());
            _file = Some(file);
            args
        }
    };
    args.push(target(root, folder));
    svn.run_in(Some(root), args, &Cancel::default(), |out| {
        io::copy(out, &mut io::sink())
            .map(drop)
            .map_err(|e| SvnError::Io(e.to_string()))
    })
    .map_err(failed)
}

/// Adds `rule`, or removes it. `None` is that there was nothing to do.
pub(super) fn change(
    svn: &SvnCli,
    root: &Path,
    rule: &Rule,
    add: bool,
) -> Result<Option<RuleChange>, RevertError> {
    let name = rule.property();
    let before = read(svn, root, &rule.folder, name)?;
    let is_there = lines(before.as_deref().unwrap_or_default()).contains(&rule.pattern);
    if is_there == add {
        return Ok(None);
    }
    let new = match (add, &before) {
        (true, before) => Some(with(before.as_deref(), &rule.pattern)),
        (false, Some(before)) => Some(without(before, &rule.pattern)),
        (false, None) => None,
    };
    let new = new.filter(|value| !value.is_empty());
    write(svn, root, &rule.folder, name, new.as_deref())?;
    // As it is now, so Undo can tell whether it was changed after this.
    let after = read(svn, root, &rule.folder, name)?;
    if after != new {
        write(svn, root, &rule.folder, name, before.as_deref())?;
        return Err(RevertError::new(
            RevertProblem::RuleFailed,
            "Subversion didn't write the rules as they were, so they were put back.",
        ));
    }
    Ok(Some(RuleChange {
        rule: rule.clone(),
        added: add,
        before,
        after,
    }))
}

pub(super) fn undo(svn: &SvnCli, root: &Path, change: &RuleChange) -> Result<(), RevertError> {
    let (folder, name) = (&change.rule.folder, change.rule.property());
    if read(svn, root, folder, name)? != change.after {
        return Err(RevertError::new(RevertProblem::RuleChangedAfter, ""));
    }
    write(svn, root, folder, name, change.before.as_deref())
}

/// The ignored items under `root`, sorted by path, and why they are.
pub(super) fn ignored(
    svn: &SvnCli,
    root: &Path,
    cancel: &Cancel,
) -> Result<Vec<Ignored>, SvnError> {
    let args = ["status", "--no-ignore", "--xml", "--non-interactive", "."];
    let paths = svn.run_in(Some(root), args, cancel, |out| {
        xml::paths(BufReader::with_capacity(64 * 1024, out), root, |state| {
            state == "ignored"
        })
    })?;
    if paths.is_empty() {
        return Ok(Vec::new());
    }
    let rules = |name| -> Result<HashMap<String, Vec<String>>, SvnError> {
        let found = found(svn, root, name, cancel)?.into_iter();
        Ok(found.map(|(at, value)| (at, lines(&value))).collect())
    };
    let (here, below) = (rules(HERE)?, rules(BELOW)?);
    let args = [
        "propget",
        "--show-inherited-props",
        "--xml",
        "--non-interactive",
        BELOW,
        ".",
    ];
    let inherited = svn.run_in(Some(root), args, cancel, |out| {
        xml::properties(BufReader::new(out), root)
    })?;
    let at = from_here(root);
    let above: Vec<String> = inherited
        .into_iter()
        .filter(|(path, _)| at(path) != ".")
        .flat_map(|(_, values)| values)
        .flat_map(|(_, value)| lines(&value))
        .collect();

    let reason = |path: &str| {
        let (folder, name) = path.rsplit_once('/').unwrap_or((".", path));
        let first = |rules: &HashMap<String, Vec<String>>, at: &str, below| {
            let rules = rules.get(at)?;
            let pattern = rules.iter().find(|pattern| matches(pattern, name))?;
            Some(Rule {
                folder: at.to_owned(),
                below,
                pattern: pattern.clone(),
            })
        };
        let own = first(&here, folder, false);
        let mut up = Some(folder);
        let mut found = own;
        while let (None, Some(at)) = (&found, up) {
            found = first(&below, at, true);
            up = match at {
                "." => None,
                _ => Some(at.rsplit_once('/').map_or(".", |(parent, _)| parent)),
            };
        }
        if let Some(rule) = found {
            return Reason::Rule(rule);
        }
        match above.iter().find(|pattern| matches(pattern, name)) {
            Some(pattern) => Reason::Above(pattern.clone()),
            None => Reason::Settings,
        }
    };
    let found = paths.into_iter().map(|path| Ignored {
        reason: reason(&path),
        path,
    });
    Ok(found.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loose(path: &str) -> Change {
        Change {
            path: path.to_owned(),
            kind: ChangeKind::Unversioned,
            ..Change::default()
        }
    }

    #[test]
    fn patterns_match_as_in_subversion() {
        for (pattern, name, expected) in [
            ("*.log", "a.log", true),
            ("*.log", ".log", true),
            ("*.log", "a.LOG", false),
            ("*.log", "a.log.txt", false),
            ("a*b*c", "aXbYbc", true),
            ("a?c", "abc", true),
            ("a?c", "ac", false),
            ("[ab]x", "bx", true),
            ("[!ab]x", "bx", false),
            ("[a-c]x", "bx", true),
            ("[]]x", "]x", true),
            ("\\[a\\].txt", "[a].txt", true),
            ("\\[a\\].txt", "a.txt", false),
            ("[a", "[a", false),
            (" lead.txt", " lead.txt", true),
            ("*", "", true),
        ] {
            assert_eq!(matches(pattern, name), expected, "{pattern} {name}");
        }
    }

    #[test]
    fn a_rule_hides_only_what_it_says() {
        let rule = |path, reach| Rule::new(&loose(path), reach, false);
        let item = rule("d/[a]*.txt", Reach::Item).unwrap();
        assert_eq!((&*item.folder, &*item.pattern), ("d", "\\[a\\]\\*.txt"));
        assert!(item.hides("d/[a]*.txt") && !item.hides("[a]*.txt"));
        let here = rule("d/a.log", Reach::Extension).unwrap();
        assert!(here.hides("d/b.log") && !here.hides("d/e/b.log"));
        let below = rule("d/a.log", Reach::Below).unwrap();
        assert!(below.hides("d/b.log") && below.hides("d/e/b.log") && !below.hides("b.log"));
        let top = rule("a.log", Reach::Below).unwrap();
        assert!(top.hides("x/y/z.log") && top.folder == ".");
        // `.env` is a name, not an extension.
        assert_eq!(rule(".env", Reach::Extension), None);
        assert_eq!(rule("Makefile", Reach::Below), None);
        assert_eq!(Rule::new(&loose("v1.2"), Reach::Extension, true), None);
    }

    #[test]
    fn the_other_rules_stay_as_they_are() {
        let old = b"b\n\n  a \n*.tmp";
        assert_eq!(with(Some(old), "c"), b"b\n\n  a \n*.tmp\nc\n");
        assert_eq!(with(None, "c"), b"c\n");
        assert_eq!(without(b"b\n\nc\n a\nc", "c"), b"b\n\n a\n");
        assert_eq!(without(b"b\ncc\n", "c"), b"b\ncc\n");
        assert_eq!(lines(b"b\n\n  a \n"), ["b", "  a "]);
    }
}
