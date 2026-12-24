//! Taking changes back and undoing that, against the real `svn`.

mod common;

use std::{
    collections::BTreeMap,
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use common::{Fixture, svn_program};
use selene_svn::svn::{
    Cancel, Change, ChangeKind, Diff, RevertError, RevertProblem, Reverted, Seen, SvnBackend,
    SvnCli, Swap, covered, find,
};

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

fn kept(fixture: &Fixture) -> PathBuf {
    fixture.repository().with_file_name("kept")
}

fn status(fixture: &Fixture) -> Vec<Change> {
    client().status(&fixture.wc, &Cancel::default()).unwrap()
}

/// What the UI passes for the change at `path`.
fn items(fixture: &Fixture, path: &str) -> (Vec<Change>, Seen) {
    let changes = status(fixture);
    let picked = &changes[find(&changes, path).unwrap()];
    let seen = Seen::of(&picked.on_disk(&fixture.wc));
    let items = covered(&changes, path);
    (
        items.into_iter().map(|at| changes[at].clone()).collect(),
        seen,
    )
}

fn revert(fixture: &Fixture, path: &str) -> Result<Reverted, RevertError> {
    let (items, seen) = items(fixture, path);
    client().revert(&fixture.wc, path, &items, &seen, &kept(fixture))
}

fn undo(fixture: &Fixture, reverted: &Reverted) -> Result<(), RevertError> {
    client().undo(&fixture.wc, reverted)
}

/// Every file and folder with its content and read-only mark, the status, and the
/// properties.
#[derive(Debug, PartialEq)]
struct Everything {
    files: BTreeMap<String, Option<(Vec<u8>, bool)>>,
    status: Vec<Change>,
    properties: String,
}

fn everything(fixture: &Fixture) -> Everything {
    fn walk(root: &Path, folder: &Path, files: &mut BTreeMap<String, Option<(Vec<u8>, bool)>>) {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path();
            let name = path.strip_prefix(root).unwrap().display().to_string();
            if name == ".svn" {
                continue;
            }
            if path.is_dir() {
                files.insert(name, None);
                walk(root, &path, files);
            } else {
                let read_only = fs::metadata(&path).unwrap().permissions().readonly();
                files.insert(name, Some((fs::read(&path).unwrap(), read_only)));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(&fixture.wc, &fixture.wc, &mut files);
    Everything {
        files,
        status: status(fixture),
        // `svn` puts the attributes in any order.
        properties: fixture
            .svn(&["proplist", "-v", "-R", "--xml", "."])
            .replace("\r\n   encoding=\"base64\"", ""),
    }
}

/// Sets a property without giving `svn` the value as an argument.
fn set(fixture: &Fixture, name: &str, value: &[u8], path: &str) {
    let file = fixture.repository().with_file_name("value");
    fs::write(&file, value).unwrap();
    let file = file.display().to_string();
    let mut args = vec!["propset", name, "--file", &file, path];
    if name.starts_with("svn:") {
        args.extend(["--encoding", "UTF-8"]);
    }
    fixture.svn(&args);
}

/// Reverts `path`, checks that only `left` still differs, and undoes it.
fn there_and_back(fixture: &Fixture, path: &str, left: &[&str]) {
    let before = everything(fixture);
    let reverted = revert(fixture, path).unwrap_or_else(|e| panic!("{path}: {e:?}"));
    let now = status(fixture);
    let now: Vec<&str> = now.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(now, left, "after reverting {path}");
    undo(fixture, &reverted).unwrap_or_else(|e| panic!("undoing {path}: {e:?}"));
    assert_eq!(everything(fixture), before, "after undoing {path}");
}

/// A committed tree: `a.txt`, `icon@2x.txt`, `naïve.txt`, and in `d` `1.txt`, `2.txt`
/// and `in/3.txt`.
fn tree() -> Fixture {
    let fixture = Fixture::empty();
    fs::create_dir_all(fixture.wc.join("d/in")).unwrap();
    for path in [
        "a.txt",
        "icon@2x.txt",
        "naïve.txt",
        "d/1.txt",
        "d/2.txt",
        "d/in/3.txt",
    ] {
        fixture.write(path, &format!("{path}\n"));
    }
    fixture.commit_all();
    fixture
}

#[test]
fn a_changed_file_comes_back_with_its_properties_and_marks() {
    let fixture = tree();
    fixture.write("a.txt", "mine\r\nand more");
    set(&fixture, "color", b"blue\r\n\x00\xFF", "a.txt");
    set(&fixture, "svn:needs-lock", b"*", "a.txt");
    let reverted = revert(&fixture, "a.txt").unwrap();
    assert_eq!(fixture.read("a.txt"), "a.txt\n");
    assert_eq!(status(&fixture), []);
    let copy = fs::read_to_string(reverted.kept.join("a.txt")).unwrap();
    assert_eq!(copy, "mine\r\nand more");
    let about = fs::read_to_string(reverted.kept.join("About this revert.txt")).unwrap();
    assert!(about.contains("Property color"), "{about}");
    undo(&fixture, &reverted).unwrap();
    there_and_back(&fixture, "a.txt", &[]);

    let mut permissions = fs::metadata(fixture.wc.join("a.txt"))
        .unwrap()
        .permissions();
    permissions.set_readonly(true);
    fs::set_permissions(fixture.wc.join("a.txt"), permissions).unwrap();
    there_and_back(&fixture, "a.txt", &[]);
}

#[test]
fn names_that_svn_reads_in_a_special_way() {
    let fixture = tree();
    for path in ["icon@2x.txt", "naïve.txt"] {
        fixture.write(path, "mine\n");
    }
    there_and_back(&fixture, "icon@2x.txt", &["naïve.txt"]);
    there_and_back(&fixture, "naïve.txt", &["icon@2x.txt"]);
    fixture.svn(&["move", "--force", "icon@2x.txt@", "new@3x.txt"]);
    there_and_back(&fixture, "new@3x.txt", &["naïve.txt"]);
}

#[test]
fn names_that_svn_cannot_read_as_arguments() {
    let fixture = tree();
    fixture.write("日本.txt", "one\n");
    fixture.commit_all();
    fixture.write("日本.txt", "mine\n");
    set(&fixture, "note", b"n", ".");
    let before = everything(&fixture);
    match revert(&fixture, "日本.txt") {
        Ok(reverted) => {
            assert_eq!(fixture.read("日本.txt"), "one\n");
            undo(&fixture, &reverted).unwrap();
        }
        // Without short names on this drive there is no way to name it.
        Err(error) => assert_eq!(error.problem, RevertProblem::Unsupported, "{error:?}"),
    }
    assert_eq!(everything(&fixture), before);
}

#[test]
fn properties_go_back_alone() {
    let fixture = tree();
    set(&fixture, "svn:ignore", "*.o\nnaïve\n".as_bytes(), "d");
    set(&fixture, "note", b"top", ".");
    fixture.write("d/1.txt", "mine\n");
    there_and_back(&fixture, "d", &[".", "d/1.txt"]);
    there_and_back(&fixture, ".", &["d", "d/1.txt"]);
}

#[test]
fn an_added_item_stays_on_disk() {
    let fixture = tree();
    fs::create_dir_all(fixture.wc.join("new/in")).unwrap();
    fixture.write("new/x.txt", "x\n");
    fixture.write("new/in/y.bin", "y\0\n");
    fixture.svn(&["add", "new"]);
    fixture.write("new/loose.txt", "loose\n");
    set(&fixture, "color", b"blue", "new/x.txt");
    fixture.svn(&["propdel", "svn:mime-type", "new/in/y.bin"]);
    there_and_back(
        &fixture,
        "new/x.txt",
        &[
            "new",
            "new/in",
            "new/in/y.bin",
            "new/loose.txt",
            "new/x.txt",
        ],
    );
    let reverted = revert(&fixture, "new").unwrap();
    assert_eq!(fixture.read("new/x.txt"), "x\n");
    // It stays what it is, so it may change in between.
    fixture.write("new/x.txt", "changed\n");
    undo(&fixture, &reverted).unwrap();
    assert_eq!(fixture.read("new/x.txt"), "changed\n");
    there_and_back(&fixture, "new", &["new"]);
    fs::remove_file(fixture.wc.join("new/x.txt")).unwrap();
    there_and_back(
        &fixture,
        "new/x.txt",
        &["new", "new/in", "new/in/y.bin", "new/loose.txt"],
    );
}

#[test]
fn copied_and_moved_files_come_back_with_their_edits() {
    let fixture = tree();
    fixture.svn(&["copy", "a.txt", "copy.txt"]);
    fixture.write("copy.txt", "edited\n");
    set(&fixture, "color", b"blue", "copy.txt");
    fixture.svn(&["move", "d/1.txt", "moved.txt"]);
    fixture.write("moved.txt", "edited too\n");
    there_and_back(&fixture, "copy.txt", &["d/1.txt", "moved.txt"]);
    // Both halves, whichever was picked.
    there_and_back(&fixture, "moved.txt", &["copy.txt"]);
    there_and_back(&fixture, "d/1.txt", &["copy.txt"]);
}

#[test]
fn a_moved_folder_comes_back_with_all_that_was_done_in_it() {
    let fixture = tree();
    fixture.svn(&["move", "d", "e"]);
    fixture.write("e/1.txt", "edited\n");
    fixture.svn(&["delete", "e/2.txt"]);
    fs::create_dir(fixture.wc.join("e/more")).unwrap();
    fixture.write("e/new.txt", "new\n");
    fixture.write("e/more/newer.txt", "newer\n");
    fixture.svn(&["add", "e/new.txt", "e/more"]);
    fixture.svn(&["move", "e/in/3.txt", "out.txt"]);
    let before = everything(&fixture);
    let reverted = revert(&fixture, "e").unwrap();
    assert!(fixture.wc.join("d/in/3.txt").exists());
    assert_eq!(status(&fixture), []);
    // Subversion deletes added files too when they are in there.
    assert!(!fixture.wc.join("e").exists());
    for (path, text) in [("e/new.txt", "new\n"), ("e/more/newer.txt", "newer\n")] {
        assert_eq!(fs::read_to_string(reverted.kept.join(path)).unwrap(), text);
    }
    undo(&fixture, &reverted).unwrap();
    assert_eq!(everything(&fixture), before);
}

#[test]
fn a_copy_in_an_added_folder() {
    let fixture = tree();
    fixture.svn(&["mkdir", "new"]);
    fixture.svn(&["copy", "d", "new/d"]);
    fixture.svn(&["move", "a.txt", "new/a.txt"]);
    fixture.write("new/d/1.txt", "edited\n");
    fixture.write("new/a.txt", "edited too\n");
    fixture.write("new/loose.txt", "loose\n");
    there_and_back(&fixture, "new", &["new"]);
    there_and_back(
        &fixture,
        "a.txt",
        &["new", "new/d", "new/d/1.txt", "new/loose.txt"],
    );
}

#[test]
fn a_copied_folder_with_other_files_in_it_is_refused() {
    let fixture = tree();
    fixture.svn(&["copy", "d", "e"]);
    there_and_back(&fixture, "e", &[]);
    fixture.write("e/loose.txt", "only here\n");
    set(&fixture, "svn:ignore", b"loose.txt", "e");
    let before = everything(&fixture);
    let error = revert(&fixture, "e").unwrap_err();
    assert_eq!(error.problem, RevertProblem::Unsupported);
    assert!(error.detail.contains("e/loose.txt"), "{}", error.detail);
    assert_eq!(everything(&fixture), before);
}

#[test]
fn deleted_and_missing_items_go_away_again() {
    let fixture = tree();
    fixture.svn(&["delete", "a.txt"]);
    there_and_back(&fixture, "a.txt", &[]);
    // Another file in its place.
    fixture.write("a.txt", "another\n");
    there_and_back(&fixture, "a.txt", &[]);
    fs::remove_file(fixture.wc.join("naïve.txt")).unwrap();
    there_and_back(&fixture, "naïve.txt", &["a.txt"]);

    fs::remove_dir_all(fixture.wc.join("d")).unwrap();
    there_and_back(&fixture, "d", &["a.txt", "naïve.txt"]);
    there_and_back(&fixture, "d/in/3.txt", &["a.txt", "naïve.txt"]);
}

#[test]
fn a_deleted_folder_with_files_in_its_place() {
    let fixture = tree();
    fixture.svn(&["move", "d/2.txt", "out.txt"]);
    fixture.svn(&["delete", "d"]);
    there_and_back(&fixture, "d", &[]);
    fs::create_dir_all(fixture.wc.join("d")).unwrap();
    fixture.write("d/1.txt", "in the way\n");
    there_and_back(&fixture, "d", &[]);
}

#[test]
fn a_replaced_file_is_replaced_again() {
    let fixture = tree();
    fixture.svn(&["delete", "a.txt"]);
    fixture.write("a.txt", "another\n");
    fixture.svn(&["add", "a.txt"]);
    assert_eq!(status(&fixture)[0].kind, ChangeKind::Replaced);
    there_and_back(&fixture, "a.txt", &[]);
    fixture.svn(&["revert", "a.txt"]);
    fixture.svn(&["delete", "a.txt"]);
    fixture.svn(&["copy", "d/1.txt", "a.txt"]);
    there_and_back(&fixture, "a.txt", &[]);
}

#[test]
fn a_rename_in_upper_and_lower_case_only() {
    let mut fixture = tree();
    // `svn` can't do this in a folder that is given by its short name.
    let long = fs::canonicalize(&fixture.wc).unwrap();
    fixture.wc = long.to_str().unwrap().trim_start_matches(r"\\?\").into();
    fixture.svn(&["move", "a.txt", "A.txt"]);
    fixture.write("A.txt", "edited\n");
    there_and_back(&fixture, "A.txt", &[]);
    there_and_back(&fixture, "a.txt", &[]);
}

#[test]
fn many_items_at_once() {
    let fixture = tree();
    fs::create_dir(fixture.wc.join("many")).unwrap();
    for at in 0..250 {
        fixture.write(&format!("many/{at}.txt"), "text\n");
    }
    fixture.svn(&["add", "many"]);
    there_and_back(&fixture, "many", &["many"]);
}

#[test]
fn what_changed_since_it_was_shown_is_left_alone() {
    let fixture = tree();
    fixture.write("a.txt", "mine\n");
    let (items_then, seen) = items(&fixture, "a.txt");
    let refused = |fixture: &Fixture| {
        let before = everything(fixture);
        let error = client()
            .revert(&fixture.wc, "a.txt", &items_then, &seen, &kept(fixture))
            .unwrap_err();
        assert_eq!(error.problem, RevertProblem::Changed);
        assert_eq!(everything(fixture), before);
    };
    fixture.write("a.txt", "mine, and more\n");
    refused(&fixture);
    set(&fixture, "color", b"blue", "a.txt");
    refused(&fixture);
    fixture.svn(&["revert", "a.txt"]);
    refused(&fixture);
    // No empty folders are left behind.
    assert!(!kept(&fixture).exists());
}

#[test]
fn a_file_in_use_is_left_alone() {
    let fixture = tree();
    fixture.write("a.txt", "mine\n");
    let hold = || {
        let mut options = fs::OpenOptions::new();
        options.read(true).share_mode(1);
        options.open(fixture.wc.join("a.txt")).unwrap()
    };
    let held = hold();
    let error = revert(&fixture, "a.txt").unwrap_err();
    assert_eq!(error.problem, RevertProblem::InUse);
    assert_eq!(fixture.read("a.txt"), "mine\n");
    drop(held);
    let reverted = revert(&fixture, "a.txt").unwrap();
    let held = hold();
    let error = undo(&fixture, &reverted).unwrap_err();
    assert_eq!(error.problem, RevertProblem::UndoInUse);
    drop(held);
    undo(&fixture, &reverted).unwrap();
    assert_eq!(fixture.read("a.txt"), "mine\n");
}

#[test]
fn a_conflict_is_refused() {
    let fixture = tree();
    fixture.commit_elsewhere("d/1.txt", "theirs\n");
    fixture.write("d/1.txt", "mine\n");
    fixture.svn(&["update", "--accept", "postpone"]);
    let before = everything(&fixture);
    let error = revert(&fixture, "d/1.txt").unwrap_err();
    assert_eq!(error.problem, RevertProblem::Unsupported, "{error:?}");
    assert_eq!(everything(&fixture), before);
}

#[test]
fn undo_never_overwrites_what_came_after() {
    let fixture = tree();
    let refused = |reverted: &Reverted| {
        let before = everything(&fixture);
        let error = undo(&fixture, reverted).unwrap_err();
        assert_eq!(error.problem, RevertProblem::ChangedAfter, "{error:?}");
        assert_eq!(error.kept.as_ref(), Some(&reverted.kept));
        assert_eq!(everything(&fixture), before);
    };
    fixture.write("a.txt", "mine\n");
    let reverted = revert(&fixture, "a.txt").unwrap();
    fixture.write("a.txt", "later\n");
    refused(&reverted);
    assert_eq!(
        fs::read_to_string(reverted.kept.join("a.txt")).unwrap(),
        "mine\n"
    );
    fixture.svn(&["revert", "a.txt"]);

    // Something new where the copy was.
    fixture.svn(&["copy", "a.txt", "copy.txt"]);
    let reverted = revert(&fixture, "copy.txt").unwrap();
    fixture.write("copy.txt", "later\n");
    refused(&reverted);
    fs::remove_file(fixture.wc.join("copy.txt")).unwrap();

    // Something new in a folder that Undo would delete.
    fixture.svn(&["delete", "d"]);
    let reverted = revert(&fixture, "d").unwrap();
    fixture.write("d/in/later.txt", "later\n");
    refused(&reverted);
}

fn shown(fixture: &Fixture, path: &str) -> (Change, String, String) {
    let changes = status(fixture);
    let change = changes[find(&changes, path).unwrap()].clone();
    let diff = client().diff(&fixture.wc, &change, &Cancel::default());
    match diff.unwrap() {
        Diff::Text { old, new } => (change, old, new),
        diff => panic!("{diff:?}"),
    }
}

fn revert_lines(
    fixture: &Fixture,
    (change, old, new): &(Change, String, String),
    swaps: &[Swap],
) -> Result<Reverted, RevertError> {
    client().revert_lines(&fixture.wc, change, (old, new), swaps, &kept(fixture))
}

const SECOND: &[Swap] = &[Swap {
    old: 1..2,
    new: 1..2,
}];

#[test]
fn lines_go_back_and_the_rest_stays() {
    let fixture = tree();
    let write = |bytes: &[u8]| fs::write(fixture.wc.join("d/1.txt"), bytes).unwrap();
    let read = || fs::read(fixture.wc.join("d/1.txt")).unwrap();
    write(b"one\r\ntwo\r\nthree\r\n");
    fixture.commit_all();
    write(b"ONE\r\nTWO\r\nthree\r\n\xFF");
    let before = everything(&fixture);
    let reverted = revert_lines(&fixture, &shown(&fixture, "d/1.txt"), SECOND).unwrap();
    assert_eq!(read(), b"ONE\r\ntwo\r\nthree\r\n\xFF");
    undo(&fixture, &reverted).unwrap();
    assert_eq!(everything(&fixture), before);

    // One after the other, and back in the other order.
    let first = revert_lines(&fixture, &shown(&fixture, "d/1.txt"), SECOND).unwrap();
    let swaps = [Swap {
        old: 0..1,
        new: 0..1,
    }];
    let second = revert_lines(&fixture, &shown(&fixture, "d/1.txt"), &swaps).unwrap();
    assert_eq!(read(), b"one\r\ntwo\r\nthree\r\n\xFF");
    let error = undo(&fixture, &first).unwrap_err();
    assert_eq!(error.problem, RevertProblem::ChangedAfter);
    undo(&fixture, &second).unwrap();
    undo(&fixture, &first).unwrap();
    assert_eq!(everything(&fixture), before);
}

#[test]
fn lines_are_compared_with_the_file_as_svn_writes_it() {
    // Keywords and line ends of the committed version are as in the file.
    let fixture = tree();
    fixture.write("a.txt", "$Revision$\ntwo\n");
    set(&fixture, "svn:keywords", b"Revision", "a.txt");
    set(&fixture, "svn:eol-style", b"native", "a.txt");
    fixture.commit_all();
    let text = fixture.read("a.txt");
    assert!(text.contains("$Revision: 2 $\r\n"), "{text:?}");
    fixture.write("a.txt", &text.replace("two", "TWO"));
    revert_lines(&fixture, &shown(&fixture, "a.txt"), SECOND).unwrap();
    assert_eq!(fixture.read("a.txt"), text);
    assert_eq!(status(&fixture), []);
}

#[test]
fn lines_of_a_file_that_changed_or_is_in_use_stay() {
    let fixture = tree();
    fixture.write("a.txt", "one\ntwo\n");
    fixture.commit_all();
    fixture.write("a.txt", "one\nTWO\n");
    let then = shown(&fixture, "a.txt");
    let held = fs::File::open(fixture.wc.join("a.txt")).unwrap();
    let error = revert_lines(&fixture, &then, SECOND).unwrap_err();
    assert_eq!(error.problem, RevertProblem::InUse);
    drop(held);
    fixture.write("a.txt", "one\nTWO!\n");
    let error = revert_lines(&fixture, &then, SECOND).unwrap_err();
    assert_eq!(error.problem, RevertProblem::Changed);
    assert_eq!(fixture.read("a.txt"), "one\nTWO!\n");
    assert!(!kept(&fixture).exists());
}
