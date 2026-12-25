//! Reading and resolving conflicts, against the real `svn`.

mod common;

use std::{fs, os::windows::fs::OpenOptionsExt, path::PathBuf};

use common::{Fixture, svn_program};
use selene_svn::svn::{
    Cancel, ChangeKind, Choice, Conflict, Merged, Part, Resolution, ResolveError, ResolveProblem,
    Shape, Side, SvnBackend, SvnCli,
};

const BASE: &str = "one\ntwo\nthree\nfour\nfive\nsix\nseven\n";

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

/// `path` with `base` committed, then `theirs` committed by someone else while `mine`
/// is here.
fn fight(path: &str, base: &[u8], mine: &[u8], theirs: &[u8]) -> Fixture {
    let fixture = Fixture::empty();
    fs::write(fixture.wc.join(path), base).unwrap();
    fixture.commit_all();
    let other = fixture.other();
    fs::write(other.join(path), theirs).unwrap();
    fixture.commit_other();
    fs::write(fixture.wc.join(path), mine).unwrap();
    fixture.svn(&["update", "--accept", "postpone"]);
    fixture
}

fn read(fixture: &Fixture, path: &str) -> Conflict {
    client()
        .conflict(&fixture.wc, path, &Cancel::default())
        .unwrap()
}

fn kept(fixture: &Fixture) -> PathBuf {
    fixture.repository().with_file_name("kept")
}

fn resolve(
    fixture: &Fixture,
    path: &str,
    conflict: &Conflict,
    how: Resolution,
) -> Result<PathBuf, ResolveError> {
    client().resolve(&fixture.wc, path, conflict, &how, &kept(fixture))
}

fn text(conflict: &Conflict) -> &Merged {
    match &conflict.shape {
        Shape::Text(merged) => merged,
        shape => panic!("{shape:?}"),
    }
}

fn kinds(fixture: &Fixture) -> Vec<(String, ChangeKind)> {
    let changes = client().status(&fixture.wc, &Cancel::default()).unwrap();
    changes.into_iter().map(|c| (c.path, c.kind)).collect()
}

fn modified(path: &str) -> Vec<(String, ChangeKind)> {
    vec![(path.to_owned(), ChangeKind::Modified)]
}

#[test]
fn choices_keep_what_merged_by_itself() {
    // CRLF, and in line 7 a change of theirs that is not in conflict.
    let dos = |text: &str| text.replace('\n', "\r\n").into_bytes();
    let mine = BASE.replace("two", "mine");
    let theirs = BASE.replace("two", "theirs").replace("seven", "7");
    let results = [
        (Choice::Mine, "mine\n"),
        (Choice::Theirs, "theirs\n"),
        (Choice::Both, "mine\ntheirs\n"),
        (Choice::BothSwapped, "theirs\nmine\n"),
    ];
    for (choice, chosen) in results {
        let fixture = fight("icon@2x.txt", &dos(BASE), &dos(&mine), &dos(&theirs));
        let conflict = read(&fixture, "icon@2x.txt");
        assert_eq!(conflict.revision, Some(2));
        assert_eq!(
            text(&conflict).parts()[1],
            Part::Conflict {
                mine: "mine\n".into(),
                base: "two\n".into(),
                theirs: "theirs\n".into(),
            }
        );
        let before = fixture.read("icon@2x.txt");
        let choices = Resolution::Choices(vec![choice]);
        let copies = resolve(&fixture, "icon@2x.txt", &conflict, choices).unwrap();
        let wanted = format!("one\n{chosen}three\nfour\nfive\nsix\n7\n").replace('\n', "\r\n");
        assert_eq!(fixture.read("icon@2x.txt"), wanted);
        // With all of theirs, it is what the server has.
        let left = if choice == Choice::Theirs {
            vec![]
        } else {
            modified("icon@2x.txt")
        };
        assert_eq!(kinds(&fixture), left);
        // The file as it was, and mine.
        let kept = |name: &str| fs::read_to_string(copies.join(name)).unwrap();
        assert_eq!(kept("icon@2x.txt"), before);
        assert_eq!(kept("icon@2x.txt.mine").into_bytes(), dos(&mine));
    }
}

#[test]
fn a_typed_result_is_written_as_it_is() {
    let fixture = fight("日本.txt", b"a\n", b"b\n", b"c\n");
    let conflict = read(&fixture, "日本.txt");
    let result = Resolution::Text("typed\nby hand\n".into());
    resolve(&fixture, "日本.txt", &conflict, result).unwrap();
    assert_eq!(fixture.read("日本.txt"), "typed\nby hand\n");
    assert_eq!(kinds(&fixture), modified("日本.txt"));
}

#[test]
fn nothing_is_written_when_the_file_changed_meanwhile() {
    let fixture = fight("a.txt", b"a\n", b"b\n", b"c\n");
    let conflict = read(&fixture, "a.txt");
    fixture.write("a.txt", "work of hours\n");
    let theirs = Resolution::Choices(vec![Choice::Theirs]);
    let error = resolve(&fixture, "a.txt", &conflict, theirs).unwrap_err();
    assert_eq!(error.problem, ResolveProblem::Changed);
    assert_eq!(fixture.read("a.txt"), "work of hours\n");
    assert!(!kept(&fixture).exists());

    // Read again, it is that text, without a conflict to choose in.
    let again = read(&fixture, "a.txt");
    assert!(!again.same_as(&conflict));
    assert_eq!(text(&again).parts(), [Part::Same("work of hours\n".into())]);
    let nothing = || Resolution::Choices(vec![]);
    resolve(&fixture, "a.txt", &again, nothing()).unwrap();
    assert_eq!(fixture.read("a.txt"), "work of hours\n");
    assert_eq!(kinds(&fixture), modified("a.txt"));

    // Resolved in another program, it is not done twice.
    let error = resolve(&fixture, "a.txt", &again, nothing()).unwrap_err();
    assert_eq!(error.problem, ResolveProblem::Changed);
}

#[test]
fn a_file_in_use_stays_in_conflict() {
    let fixture = fight("a.txt", b"a\n", b"b\n", b"c\n");
    let conflict = read(&fixture, "a.txt");
    let before = fixture.read("a.txt");
    let mine = || Resolution::Choices(vec![Choice::Mine]);
    for used in ["a.txt", "a.txt.mine", "a.txt.r2"] {
        // Others may read it, and not write or remove it.
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(fixture.wc.join(used))
            .unwrap();
        let error = resolve(&fixture, "a.txt", &conflict, mine()).unwrap_err();
        assert_eq!(error.problem, ResolveProblem::InUse, "{used}");
        drop(open);
        assert_eq!(fixture.read("a.txt"), before);
        assert_eq!(kinds(&fixture)[0].1, ChangeKind::Conflicted);
    }
    resolve(&fixture, "a.txt", &conflict, mine()).unwrap();
    assert_eq!(fixture.read("a.txt"), "b\n");
}

#[test]
fn a_file_that_is_not_text_is_kept_whole() {
    // Subversion takes UTF-16 for binary too, and makes no `.mine` for either.
    let wide = |text: &str| -> Vec<u8> {
        let units = text.encode_utf16().flat_map(u16::to_le_bytes);
        [0xFF, 0xFE].into_iter().chain(units).collect()
    };
    let files = [
        (vec![0, 1], vec![0, 2, 2], vec![0, 3, 3, 3]),
        (wide("a\n"), wide("bb\n"), wide("ccc\n")),
    ];
    for (base, mine, theirs) in files {
        for side in [Side::Mine, Side::Theirs] {
            let fixture = fight("logo.png", &base, &mine, &theirs);
            let conflict = read(&fixture, "logo.png");
            let Shape::Whole { mine: a, theirs: b } = conflict.shape else {
                panic!("{:?}", conflict.shape);
            };
            assert_eq!((a, b), (mine.len() as u64, theirs.len() as u64));
            let copies = resolve(&fixture, "logo.png", &conflict, Resolution::Whole(side)).unwrap();
            let now = fs::read(fixture.wc.join("logo.png")).unwrap();
            assert_eq!(
                now,
                if side == Side::Mine {
                    &mine[..]
                } else {
                    &theirs
                }
            );
            assert_eq!(fs::read(copies.join("logo.png")).unwrap(), mine);
            let left = kinds(&fixture);
            assert!(
                !left.iter().any(|k| k.1 == ChangeKind::Conflicted),
                "{left:?}"
            );
        }
    }
}

#[test]
fn bytes_that_are_not_utf8_survive_a_choice() {
    let fixture = fight("a.txt", b"\xE9\na\n", b"\xE9\n\xE8\n", b"\xE9\nc\n");
    let conflict = read(&fixture, "a.txt");
    assert!(!text(&conflict).editable());
    let typed = Resolution::Text("x".into());
    let error = resolve(&fixture, "a.txt", &conflict, typed).unwrap_err();
    assert_eq!(error.problem, ResolveProblem::Other);
    let both = Resolution::Choices(vec![Choice::Both]);
    resolve(&fixture, "a.txt", &conflict, both).unwrap();
    let now = fs::read(fixture.wc.join("a.txt")).unwrap();
    assert_eq!(now, b"\xE9\n\xE8\nc\n");
}

#[test]
fn other_conflicts_are_named_and_left_alone() {
    let fixture = Fixture::empty();
    for name in ["both.txt", "props.txt", "gone.txt"] {
        fixture.write(name, "a\n");
    }
    fixture.commit_all();
    let other = fixture.other();
    for (place, value) in [(other.clone(), "blue"), (fixture.wc.clone(), "green")] {
        for name in ["both.txt", "props.txt"] {
            let file = place.join(name).display().to_string();
            fixture.svn(&["propset", "color", value, &file]);
        }
        fs::write(place.join("both.txt"), value).unwrap();
    }
    fixture.svn(&["delete", &other.join("gone.txt").display().to_string()]);
    fixture.commit_other();
    fixture.write("gone.txt", "mine\n");
    fixture.svn(&["update", "--accept", "postpone"]);

    let shape = |path| read(&fixture, path).shape;
    assert!(matches!(shape("both.txt"), Shape::TextAndProperty));
    assert!(matches!(shape("props.txt"), Shape::Property));
    let Shape::Tree(story) = shape("gone.txt") else {
        panic!("{:?}", shape("gone.txt"));
    };
    assert_eq!(
        story,
        "You changed this, and someone else deleted or moved it."
    );
    let conflict = read(&fixture, "both.txt");
    let whole = Resolution::Whole(Side::Mine);
    let error = resolve(&fixture, "both.txt", &conflict, whole).unwrap_err();
    assert_eq!(error.problem, ResolveProblem::Other);
    assert_eq!(kinds(&fixture)[0].1, ChangeKind::Conflicted);
}

#[test]
fn a_result_that_svn_could_not_record_can_be_recorded_later() {
    let fixture = fight("a.txt", b"a\n", b"b\n", b"c\n");
    let conflict = read(&fixture, "a.txt");
    // `svn` can read its database, and not write to it.
    let database = fixture.wc.join(".svn/wc.db");
    let read_only = |on| {
        let mut permissions = fs::metadata(&database).unwrap().permissions();
        permissions.set_readonly(on);
        fs::set_permissions(&database, permissions).unwrap();
    };
    read_only(true);
    let mine = Resolution::Choices(vec![Choice::Mine]);
    let error = resolve(&fixture, "a.txt", &conflict, mine).unwrap_err();
    read_only(false);
    assert_eq!(error.problem, ResolveProblem::NotRecorded, "{error:?}");

    // The result is there, and marking it is all that is left.
    assert_eq!(fixture.read("a.txt"), "b\n");
    let again = read(&fixture, "a.txt");
    resolve(&fixture, "a.txt", &again, Resolution::Choices(vec![])).unwrap();
    assert_eq!(fixture.read("a.txt"), "b\n");
    assert_eq!(kinds(&fixture), modified("a.txt"));
}

#[test]
fn a_conflict_of_a_merge_is_resolved_too() {
    let fixture = Fixture::empty();
    fs::create_dir(fixture.wc.join("trunk")).unwrap();
    fixture.write("trunk/a.txt", BASE);
    fixture.commit_all();
    fixture.svn(&["copy", "trunk", "branch"]);
    fixture.write("branch/a.txt", &BASE.replace("two", "branch"));
    fixture.write("trunk/a.txt", &BASE.replace("two", "trunk"));
    fixture.commit_all();
    fixture.svn(&["merge", "--accept", "postpone", "^/branch", "trunk"]);

    let path = "trunk/a.txt";
    assert!(fixture.read(path).contains("<<<<<<< .working"));
    let found = kinds(&fixture);
    let beside = found.iter().filter(|k| k.1 == ChangeKind::BesideConflict);
    assert_eq!(beside.count(), 3, "{found:?}");
    let conflict = read(&fixture, path);
    let both = Resolution::Choices(vec![Choice::Both]);
    resolve(&fixture, path, &conflict, both).unwrap();
    assert_eq!(fixture.read(path), BASE.replace("two", "trunk\nbranch"));
    let left = kinds(&fixture);
    assert!(left.contains(&(path.to_owned(), ChangeKind::Modified)));
    assert!(!left.iter().any(|k| k.1 == ChangeKind::BesideConflict));
}
