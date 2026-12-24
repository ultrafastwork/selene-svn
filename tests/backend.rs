//! The backend against the real `svn`.

mod common;

use common::{Fixture, svn_program};
use selene_svn::svn::{Cancel, Change, ChangeKind, Diff, SvnBackend, SvnCli, SvnError};

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

fn text(old: &str, new: &str) -> Diff {
    Diff::Text {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

#[test]
fn reads_every_kind_of_change() {
    let fixture = Fixture::new();
    let (svn, cancel) = (client(), Cancel::default());

    let info = svn.info(&fixture.wc, &cancel).unwrap();
    assert!(info.url.starts_with("file:///"), "{info:?}");
    assert_eq!(
        (info.revision.as_str(), info.relative_url.as_str()),
        ("1", "^/")
    );

    let changes = svn.status(&fixture.wc, &cancel).unwrap();
    let found: Vec<_> = changes.iter().map(|c| (c.path.as_str(), c.kind)).collect();
    assert_eq!(
        found,
        [
            ("added.txt", ChangeKind::Added),
            ("copied.txt", ChangeKind::Added),
            ("data.bin", ChangeKind::Modified),
            ("gone.txt", ChangeKind::Deleted),
            ("icon@2x.txt", ChangeKind::Modified),
            ("missing.txt", ChangeKind::Missing),
            ("naïve 日本.txt", ChangeKind::Unversioned),
            ("props@1.txt", ChangeKind::Properties),
            ("src/main.rs", ChangeKind::Modified),
        ]
    );

    let diff = |path: &str| {
        let change: &Change = changes.iter().find(|c| c.path == path).unwrap();
        svn.diff(&fixture.wc, change, &cancel).unwrap()
    };
    assert_eq!(diff("added.txt"), text("", "added\n"));
    assert_eq!(diff("copied.txt"), text("same\n", "same\n"));
    assert_eq!(diff("data.bin"), Diff::Notice("Binary file".to_owned()));
    assert_eq!(diff("gone.txt"), text("gone\n", ""));
    assert_eq!(diff("icon@2x.txt"), text("one\n", "two\n"));
    assert_eq!(diff("missing.txt"), text("missing\n", ""));
    assert_eq!(diff("naïve 日本.txt"), text("", "héllo\n"));
    assert_eq!(
        diff("src/main.rs"),
        text(
            "fn main() {\n    old();\n}\n",
            "fn main() {\n    new();\n}\n"
        )
    );
    let Diff::Properties(properties) = diff("props@1.txt") else {
        panic!("no properties")
    };
    assert!(
        properties.starts_with("Added: color\n") && properties.contains("+blue"),
        "{properties}"
    );
}

#[test]
fn a_diff_never_shows_an_outdated_old_text() {
    let fixture = Fixture::new();
    let (svn, cancel) = (client(), Cancel::default());
    let change = Change {
        path: "icon@2x.txt".to_owned(),
        ..Change::default()
    };
    let diff = || svn.diff(&fixture.wc, &change, &cancel).unwrap();
    assert_eq!(diff(), text("one\n", "two\n"));
    // The new text is always read again.
    fixture.write("icon@2x.txt", "three\n");
    assert_eq!(diff(), text("one\n", "three\n"));

    // Another client commits, updates back, and changes a property that decides how
    // the text is read. Texts of the same length, at once: nothing else tells.
    fixture.svn(&["commit", "-m", "three", "icon@2x.txt@"]);
    assert_eq!(diff(), text("three\n", "three\n"));
    fixture.svn(&["update", "-r", "1", "icon@2x.txt@"]);
    assert_eq!(diff(), text("one\n", "one\n"));
    fixture.svn(&["update", "icon@2x.txt@"]);
    assert_eq!(diff(), text("three\n", "three\n"));
    fixture.svn(&["propset", "svn:eol-style", "CRLF", "icon@2x.txt@"]);
    fixture.svn(&["commit", "-m", "line ends", "icon@2x.txt@"]);
    assert_eq!(diff(), text("three\r\n", "three\r\n"));
}

#[test]
fn an_old_text_belongs_to_its_own_working_copy() {
    let (one, two) = (Fixture::new(), Fixture::empty());
    two.write("same.txt", "another\n");
    two.commit_all();
    let (svn, cancel) = (client(), Cancel::default());
    let change = Change {
        path: "same.txt".to_owned(),
        ..Change::default()
    };
    for _ in 0..2 {
        for (fixture, old) in [(&one, "same\n"), (&two, "another\n")] {
            let diff = svn.diff(&fixture.wc, &change, &cancel).unwrap();
            assert_eq!(diff, text(old, old));
        }
    }
}

#[test]
fn a_plain_folder_is_not_a_working_copy() {
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(
        client().info(folder.path(), &Cancel::default()),
        Err(SvnError::NotAWorkingCopy(folder.path().to_path_buf()))
    );
}

#[test]
fn a_cancelled_call_does_not_run() {
    let cancel = Cancel::default();
    cancel.cancel();
    let folder = tempfile::tempdir().unwrap();
    assert_eq!(
        client().status(folder.path(), &cancel),
        Err(SvnError::Cancelled)
    );
}
