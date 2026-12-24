//! Committing with the real `svn`.

mod common;

use std::{cell::RefCell, fs, net::TcpListener, process::Command, thread, time::Duration};

use common::{Fixture, svn_program};
use selene_svn::svn::{
    Cancel, Change, ChangeKind, CommitError, CommitProblem, CommitProgress, Committed, Diff,
    SvnBackend, SvnCli,
};

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

fn status(fixture: &Fixture) -> Vec<Change> {
    client().status(&fixture.wc, &Cancel::default()).unwrap()
}

/// The paths and kinds that are still changed.
fn left(fixture: &Fixture) -> Vec<(String, ChangeKind)> {
    let changes = status(fixture).into_iter();
    changes.map(|c| (c.path, c.kind)).collect()
}

fn pick(changes: &[Change], paths: &[&str]) -> Vec<Change> {
    paths
        .iter()
        .map(|path| {
            let found = changes.iter().find(|c| c.path == *path);
            found
                .unwrap_or_else(|| panic!("{path} is not in {changes:?}"))
                .clone()
        })
        .collect()
}

fn commit(fixture: &Fixture, paths: &[&str], message: &str) -> Result<Committed, CommitError> {
    let ticked = pick(&status(fixture), paths);
    client().commit(&fixture.wc, &ticked, message, &|_| {})
}

#[test]
fn commits_only_what_is_ticked() {
    let fixture = Fixture::new();
    let changes = status(&fixture);
    let ticked = pick(&changes, &["src/main.rs", "added.txt", "gone.txt"]);
    let seen = RefCell::new(Vec::new());
    let done = client()
        .commit(&fixture.wc, &ticked, "some", &|p| seen.borrow_mut().push(p))
        .unwrap();

    assert_eq!((done.revision, done.warning), (Some(2), None));
    assert_eq!(
        fixture.changed(),
        ["A /added.txt", "D /gone.txt", "M /src/main.rs"]
    );
    let left: Vec<_> = left(&fixture).into_iter().map(|(path, _)| path).collect();
    assert_eq!(
        left,
        [
            "copied.txt",
            "data.bin",
            "icon@2x.txt",
            "missing.txt",
            "naïve 日本.txt",
            "props@1.txt"
        ]
    );
    let seen = seen.into_inner();
    assert_eq!(seen.first(), Some(&CommitProgress::Preparing));
    assert!(seen.contains(&CommitProgress::Items { done: 3, total: 3 }));
    assert!(seen.contains(&CommitProgress::Files(2)));
    assert_eq!(seen.last(), Some(&CommitProgress::Finishing));
}

#[test]
fn adds_unversioned_and_deletes_missing_items() {
    let fixture = Fixture::empty();
    fs::create_dir_all(fixture.wc.join("old/in")).unwrap();
    fixture.write("old/in/a.txt", "a");
    fixture.write("lost.txt", "lost");
    fixture.write("stays.txt", "stays");
    fixture.commit_all();
    fs::remove_dir_all(fixture.wc.join("old")).unwrap();
    fs::remove_file(fixture.wc.join("lost.txt")).unwrap();
    fs::remove_file(fixture.wc.join("stays.txt")).unwrap();
    fs::create_dir_all(fixture.wc.join("new/in")).unwrap();
    fixture.write("new/in/b@1.txt", "b");
    fixture.write("new.txt", "new");
    fixture.write("later.txt", "later");

    commit(
        &fixture,
        &["old", "old/in/a.txt", "lost.txt", "new", "new.txt"],
        "m",
    )
    .unwrap();
    assert_eq!(
        fixture.changed(),
        [
            "A /new",
            "A /new.txt",
            "A /new/in",
            "A /new/in/b@1.txt",
            "D /lost.txt",
            "D /old"
        ]
    );
    assert_eq!(
        left(&fixture),
        [
            ("later.txt".to_owned(), ChangeKind::Unversioned),
            ("stays.txt".to_owned(), ChangeKind::Missing)
        ]
    );
}

#[test]
fn a_file_renamed_only_in_case_is_not_lost() {
    let fixture = Fixture::empty();
    fixture.write("readme.txt", "text");
    fixture.commit_all();
    fs::rename(fixture.wc.join("readme.txt"), fixture.wc.join("README.txt")).unwrap();

    commit(&fixture, &["readme.txt", "README.txt"], "m").unwrap();
    assert_eq!(fixture.changed(), ["A /README.txt", "D /readme.txt"]);
    assert_eq!(fixture.read("README.txt"), "text");
}

#[test]
fn takes_every_kind_of_name() {
    let fixture = Fixture::empty();
    let names = [
        " space first.txt",
        "#hash.txt",
        "-dash.txt",
        "at@.txt",
        "at@2x.png",
        "café.txt",
        "naïve 日本.txt",
        "ends@",
    ];
    for name in names {
        fixture.write(name, "one\n");
    }
    fs::create_dir(fixture.wc.join("資料@1")).unwrap();
    fixture.write("資料@1/文.txt", "one\n");
    let mut all = names.to_vec();
    all.push("資料@1");
    commit(&fixture, &all, "add").unwrap();
    assert_eq!(left(&fixture), []);
    assert_eq!(fixture.changed().len(), 10);

    // They can be compared and committed again.
    all.pop();
    all.push("資料@1/文.txt");
    for name in &all {
        fixture.write(name, "two\n");
    }
    let changes = status(&fixture);
    for change in &changes {
        assert_eq!(
            client()
                .diff(&fixture.wc, change, &Cancel::default())
                .unwrap(),
            Diff::Text {
                old: "one\n".into(),
                new: "two\n".into()
            },
            "{}",
            change.path
        );
    }
    commit(&fixture, &all, "change").unwrap();
    assert_eq!(left(&fixture), []);
}

#[test]
fn the_working_copy_can_have_any_name() {
    for name in ["資料 @1", "at@"] {
        let fixture = Fixture::named(name);
        fixture.write("a.txt", "a");
        fixture.write("日本.txt", "b");
        fixture.svn(&["propset", "color", "blue", "."]);
        commit(&fixture, &[".", "a.txt", "日本.txt"], "m").unwrap();
        assert_eq!(fixture.changed(), ["A /a.txt", "A /日本.txt", "M /"]);
        assert_eq!(left(&fixture), []);
    }
}

#[test]
fn a_missing_file_with_an_unreadable_name_changes_nothing() {
    let fixture = Fixture::empty();
    fixture.write("日本.txt", "text");
    fixture.write("other.txt", "text");
    fixture.commit_all();
    fs::remove_file(fixture.wc.join("日本.txt")).unwrap();
    fs::remove_file(fixture.wc.join("other.txt")).unwrap();

    match commit(&fixture, &["other.txt", "日本.txt"], "m") {
        // A UTF-8 or Japanese system can name it.
        Ok(_) => assert_eq!(left(&fixture), []),
        Err(error) => {
            assert_eq!(error.problem, CommitProblem::Name);
            assert_eq!(error.detail, "日本.txt");
            assert_eq!(fixture.youngest(), 1);
            let kinds: Vec<_> = left(&fixture).into_iter().map(|(_, kind)| kind).collect();
            assert_eq!(kinds, [ChangeKind::Missing, ChangeKind::Missing]);
        }
    }
}

#[test]
fn keeps_a_message_of_many_lines() {
    let fixture = Fixture::new();
    commit(
        &fixture,
        &["src/main.rs"],
        "Première ligne\r\n\r\n日本語 🚀\n  - indented\n\n",
    )
    .unwrap();
    assert_eq!(
        fixture.message(),
        "Première ligne\n\n日本語 🚀\n  - indented"
    );
}

#[test]
fn a_folder_does_not_bring_its_children() {
    let fixture = Fixture::empty();
    fs::create_dir_all(fixture.wc.join("a/b")).unwrap();
    fixture.write("a/b/one.txt", "1");
    fixture.write("a/b/two.txt", "2");
    fixture.svn(&["add", "a"]);

    commit(&fixture, &["a"], "folder").unwrap();
    assert_eq!(fixture.changed(), ["A /a"]);
    // The new folder around it goes along, and the other file does not.
    commit(&fixture, &["a/b/one.txt"], "file").unwrap();
    assert_eq!(fixture.changed(), ["A /a/b", "A /a/b/one.txt"]);
    assert_eq!(
        left(&fixture),
        [("a/b/two.txt".to_owned(), ChangeKind::Added)]
    );
}

#[test]
fn deleted_and_copied_folders_and_moves() {
    let fixture = Fixture::empty();
    for folder in ["gone", "source"] {
        fs::create_dir(fixture.wc.join(folder)).unwrap();
        fixture.write(&format!("{folder}/a.txt"), "a");
        fixture.write(&format!("{folder}/b.txt"), "b");
    }
    fixture.write("old.txt", "old");
    fixture.commit_all();
    fixture.svn(&["delete", "gone"]);
    fixture.svn(&["copy", "source", "copy"]);
    fixture.write("copy/a.txt", "edited");
    fixture.svn(&["move", "old.txt", "new.txt"]);

    commit(&fixture, &["gone"], "delete").unwrap();
    assert_eq!(fixture.changed(), ["D /gone"]);

    // The copy is made, and the edit in it waits for its own tick.
    commit(&fixture, &["copy"], "copy").unwrap();
    assert_eq!(fixture.changed(), ["A /copy"]);
    commit(&fixture, &["copy/a.txt"], "edit").unwrap();
    assert_eq!(fixture.changed(), ["M /copy/a.txt"]);

    commit(&fixture, &["new.txt"], "move").unwrap();
    assert_eq!(fixture.changed(), ["A /new.txt", "D /old.txt"]);
    assert_eq!(left(&fixture), []);
}

#[test]
fn an_out_of_date_file_is_refused() {
    let fixture = Fixture::new();
    fixture.commit_elsewhere("src/main.rs", "theirs");
    let error = commit(&fixture, &["src/main.rs"], "mine").unwrap_err();
    assert_eq!(error.problem, CommitProblem::OutOfDate);
    assert!(error.detail.contains("main.rs"), "{}", error.detail);
    assert_eq!(fixture.youngest(), 2);
}

#[test]
fn a_hook_can_reject_a_commit_and_it_can_be_tried_again() {
    let fixture = Fixture::empty();
    fs::create_dir(fixture.wc.join("new")).unwrap();
    fixture.write("new/a.txt", "a");
    fixture.hook("pre-commit", "@echo Add a ticket number 1>&2\n@exit 1\n");

    let error = commit(&fixture, &["new"], "m").unwrap_err();
    assert_eq!(error.problem, CommitProblem::Hook);
    assert_eq!(error.detail, "Add a ticket number");
    // The folder was one line before, so its content is told.
    assert_eq!(error.added, ["new", "new/a.txt"]);
    assert_eq!(fixture.youngest(), 0);

    fixture.unhook("pre-commit");
    commit(&fixture, &["new", "new/a.txt"], "m").unwrap();
    assert_eq!(left(&fixture), []);
}

#[test]
fn a_hook_that_fails_afterwards_does_not_hide_the_revision() {
    let fixture = Fixture::new();
    fixture.hook("post-commit", "@echo mail failed 1>&2\n@exit 1\n");
    let done = commit(&fixture, &["src/main.rs"], "m").unwrap();
    assert_eq!(done.revision, Some(2));
    assert!(done.warning.unwrap().contains("mail failed"));
}

#[test]
fn a_working_copy_in_use_is_locked() {
    let fixture = Fixture::new();
    // The first commit holds its lock while the hook runs.
    fixture.hook("pre-commit", "@ping -n 6 127.0.0.1 >nul\n@exit 0\n");
    thread::scope(|scope| {
        let first = scope.spawn(|| commit(&fixture, &["src/main.rs"], "first"));
        thread::sleep(Duration::from_secs(2));
        let error = commit(&fixture, &["data.bin"], "second").unwrap_err();
        assert_eq!(error.problem, CommitProblem::WorkingCopyLocked, "{error}");
        assert_eq!(first.join().unwrap().unwrap().revision, Some(2));
    });
}

#[test]
fn a_file_that_went_missing_is_not_deleted_unasked() {
    let fixture = Fixture::new();
    let ticked = pick(&status(&fixture), &["src/main.rs"]);
    fs::remove_file(fixture.wc.join("src/main.rs")).unwrap();
    let error = client()
        .commit(&fixture.wc, &ticked, "m", &|_| {})
        .unwrap_err();
    assert_eq!(error.problem, CommitProblem::Changed);
    assert_eq!(fixture.youngest(), 1);
}

#[test]
fn a_server_that_wants_a_password_is_explained() {
    let fixture = Fixture::empty();
    let conf = fixture.repository().join("conf");
    fs::write(
        conf.join("svnserve.conf"),
        "[general]\nanon-access = read\nauth-access = write\npassword-db = passwd\n",
    )
    .unwrap();
    fs::write(conf.join("passwd"), "[users]\n").unwrap();
    let port = {
        let free = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let mut server = Command::new(svn_program().with_file_name("svnserve.exe"))
        .args(["--daemon", "--foreground", "--listen-host", "127.0.0.1"])
        .args(["--listen-port", &port.to_string(), "--root"])
        .arg(fixture.repository())
        .spawn()
        .unwrap();
    let url = format!("svn://127.0.0.1:{port}/");
    let result = std::panic::catch_unwind(|| {
        thread::sleep(Duration::from_secs(1));
        fixture.svn(&["relocate", &url]);
        fixture.write("a.txt", "a");
        commit(&fixture, &["a.txt"], "m").unwrap_err()
    });
    server.kill().unwrap();
    server.wait().unwrap();
    let error = result.unwrap();
    assert_eq!(error.problem, CommitProblem::Authentication, "{error}");

    let error = commit(&fixture, &["a.txt"], "m").unwrap_err();
    assert_eq!(error.problem, CommitProblem::Network, "{error}");
}
