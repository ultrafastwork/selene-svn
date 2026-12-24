//! What a commit of the ticked changes involves.

use super::{Change, ChangeKind};

/// The changes a commit takes, as positions in the list it was made from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    /// Every change that is committed, in the order of the list.
    pub items: Vec<usize>,
    /// Those of `items` nobody ticked. Subversion refuses the commit without
    /// them: a new folder around a ticked file, or the other half of a move.
    pub required: Vec<usize>,
    /// The unversioned ones, which are added first.
    pub add: Vec<usize>,
    /// The missing ones, which are deleted first.
    pub delete: Vec<usize>,
}

impl Plan {
    /// Plans a commit of the changes `ticked` accepts. `changes` are sorted by
    /// path, as [`SvnBackend::status`](super::SvnBackend::status) gives them.
    pub fn new(changes: &[Change], ticked: impl Fn(&Change) -> bool) -> Plan {
        let mut included = vec![false; changes.len()];
        let mut waiting: Vec<usize> = Vec::new();
        for (at, change) in changes.iter().enumerate() {
            if change.kind.can_commit() && ticked(change) {
                included[at] = true;
                waiting.push(at);
            }
        }
        let chosen = included.clone();

        // Changes in one folder follow each other, so its parents are only
        // looked up once.
        let mut last_folder = None;
        while let Some(at) = waiting.pop() {
            let change = &changes[at];
            let mut needs = Vec::new();
            if last_folder != Some(change.folder()) {
                last_folder = Some(change.folder());
                needs.extend(parents(changes, &change.path).filter(|at| is_new(&changes[*at])));
            }
            if let Some(from) = &change.moved_from {
                // The source, or the deleted folder it was in.
                needs.extend(
                    parents(changes, from)
                        .chain(find(changes, from))
                        .find(|at| is_gone(&changes[*at])),
                );
            }
            if change.kind == ChangeKind::Deleted {
                if let Some(folder) = parents(changes, &change.path)
                    .find(|at| changes[*at].kind == ChangeKind::Deleted)
                {
                    needs.push(folder);
                } else if let Some(to) = &change.moved_to {
                    needs.extend(find(changes, to).filter(|at| is_new(&changes[*at])));
                }
            }
            for need in needs {
                if !included[need] {
                    included[need] = true;
                    waiting.push(need);
                }
            }
        }

        let mut plan = Plan::default();
        // The last folder looked at, and whether a deletion takes all of it.
        let mut last: Option<(&str, bool)> = None;
        for (at, change) in changes.iter().enumerate() {
            if !included[at] {
                continue;
            }
            let folder = change.folder();
            let taken = match last {
                Some((known, taken)) if known == folder => taken,
                _ => parents(changes, &change.path).any(|parent| {
                    let kind = changes[parent].kind;
                    included[parent] && matches!(kind, ChangeKind::Deleted | ChangeKind::Missing)
                }),
            };
            last = Some((folder, taken));
            if taken {
                continue;
            }
            match change.kind {
                ChangeKind::Unversioned => plan.add.push(at),
                ChangeKind::Missing => plan.delete.push(at),
                _ => {}
            }
            if !chosen[at] {
                plan.required.push(at);
            }
            plan.items.push(at);
        }
        plan
    }
}

/// Whether `path` is `folder` or in it.
pub fn is_in(path: &str, folder: &str) -> bool {
    folder == "."
        || path
            .strip_prefix(folder)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The position of the change at `path`.
pub fn find(changes: &[Change], path: &str) -> Option<usize> {
    changes.binary_search_by(|c| c.path.as_str().cmp(path)).ok()
}

/// The positions of the changed folders around `path`, from the top.
fn parents<'a>(changes: &'a [Change], path: &'a str) -> impl Iterator<Item = usize> + 'a {
    let top = (path != ".").then_some(".");
    top.into_iter()
        .chain(path.match_indices('/').map(|(end, _)| &path[..end]))
        .filter_map(|folder| find(changes, folder))
}

fn is_new(change: &Change) -> bool {
    matches!(change.kind, ChangeKind::Added | ChangeKind::Replaced)
}

fn is_gone(change: &Change) -> bool {
    matches!(change.kind, ChangeKind::Deleted | ChangeKind::Replaced)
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

    fn moved(path: &str, kind: ChangeKind, from: Option<&str>, to: Option<&str>) -> Change {
        Change {
            moved_from: from.map(Into::into),
            moved_to: to.map(Into::into),
            ..change(path, kind)
        }
    }

    /// The paths of the plan's items and of the required ones.
    fn plan(mut changes: Vec<Change>, ticked: &[&str]) -> (Vec<String>, Vec<String>) {
        changes.sort_by(|a, b| a.path.cmp(&b.path));
        let plan = Plan::new(&changes, |c| ticked.contains(&c.path.as_str()));
        let paths = |at: Vec<usize>| at.into_iter().map(|at| changes[at].path.clone()).collect();
        (paths(plan.items), paths(plan.required))
    }

    #[test]
    fn a_ticked_folder_leaves_its_unticked_children() {
        let changes = vec![change("new", Added), change("new/a.txt", Added)];
        assert_eq!(plan(changes, &["new"]), (vec!["new".into()], vec![]));
    }

    #[test]
    fn a_file_needs_the_new_folders_around_it() {
        let changes = vec![
            change("new", Added),
            change("new/in", Added),
            change("new/in/a.txt", Added),
            change("new/in/b.txt", Added),
            change("new-er", Added),
        ];
        let (items, required) = plan(changes, &["new/in/a.txt"]);
        assert_eq!(items, ["new", "new/in", "new/in/a.txt"]);
        assert_eq!(required, ["new", "new/in"]);
    }

    #[test]
    fn a_deleted_folder_takes_what_is_in_it() {
        let changes = vec![
            change("gone", Missing),
            change("gone-not.txt", Missing),
            change("gone/a.txt", Missing),
        ];
        let (items, _) = plan(changes, &["gone", "gone/a.txt", "gone-not.txt"]);
        assert_eq!(items, ["gone", "gone-not.txt"]);
    }

    #[test]
    fn one_missing_file_does_not_delete_its_missing_folder() {
        let changes = vec![change("gone", Missing), change("gone/a.txt", Missing)];
        assert_eq!(
            plan(changes, &["gone/a.txt"]),
            (vec!["gone/a.txt".into()], vec![])
        );
    }

    #[test]
    fn both_halves_of_a_move_go_together() {
        let changes = || {
            vec![
                moved("new.txt", Added, Some("old.txt"), None),
                moved("old.txt", Deleted, None, Some("new.txt")),
            ]
        };
        assert_eq!(plan(changes(), &["new.txt"]).1, ["old.txt"]);
        assert_eq!(plan(changes(), &["old.txt"]).1, ["new.txt"]);
    }

    #[test]
    fn a_file_moved_out_of_a_deleted_folder_needs_the_folder() {
        let changes = || {
            vec![
                moved("b.txt", Added, Some("d/in/b.txt"), None),
                change("d", Deleted),
                moved("d/in/b.txt", Deleted, None, Some("b.txt")),
            ]
        };
        assert_eq!(plan(changes(), &["b.txt"]).0, ["b.txt", "d"]);
        // The folder can go alone.
        assert_eq!(plan(changes(), &["d"]).0, ["d"]);
        assert_eq!(plan(changes(), &["d/in/b.txt"]).0, ["d"]);
    }

    #[test]
    fn blocked_items_are_never_taken() {
        let changes = vec![
            change("a", Conflicted),
            change("b", Obstructed),
            change("c", Incomplete),
        ];
        assert_eq!(plan(changes, &["a", "b", "c"]), (vec![], vec![]));
    }

    #[test]
    fn adds_and_deletes_are_known() {
        let changes = [
            change("a", Unversioned),
            change("b", Missing),
            change("c", Modified),
        ];
        let plan = Plan::new(&changes, |_| true);
        assert_eq!((plan.add, plan.delete), (vec![0], vec![1]));
    }
}
