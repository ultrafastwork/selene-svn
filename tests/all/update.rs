//! Previewing and running updates against the real `svn`.

use std::{cell::Cell, fs, thread};

use crate::common::server::Server;
use crate::common::{Fixture, svn_program};
use selene_svn::svn::{
    Cancel, ChangeKind, Diff, Incoming, Meets, SvnBackend, SvnCli, UpdateError, UpdateProblem,
    Updated,
};

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

fn ask(fixture: &Fixture) -> Incoming {
    client().incoming(&fixture.wc, &Cancel::default()).unwrap()
}

fn update(fixture: &Fixture, folder: &str, to: &Incoming) -> Result<Updated, UpdateError> {
    client().update(&fixture.wc, folder, to, &Cancel::default(), &|_| {})
}

fn text(old: &str, new: &str) -> Diff {
    Diff::Text {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

const LINES: &str = "1\n2\n3\n4\n5\n6\n7\n8\n9\n";

/// A working copy with local changes, behind a server with others.
fn behind() -> Fixture {
    let fixture = Fixture::empty();
    for folder in ["src", "gone", "docs"] {
        fs::create_dir(fixture.wc.join(folder)).unwrap();
    }
    for path in [
        "src/merges@2x.txt",
        "src/fights.txt",
        "src/plain.txt",
        "gone/old.txt",
        "docs/note.txt",
        "naïve.txt",
    ] {
        fixture.write(path, LINES);
    }
    fixture.commit_all();

    let other = fixture.other();
    let theirs = LINES.replace("1\n", "theirs\n");
    for path in [
        "src/merges@2x.txt",
        "src/fights.txt",
        "src/plain.txt",
        "naïve.txt",
    ] {
        fs::write(other.join(path), &theirs).unwrap();
    }
    fs::create_dir_all(other.join("new & more/in it")).unwrap();
    fs::write(other.join("new & more/in it/50% é@1.txt"), "new\n").unwrap();
    fs::write(other.join("in the way.txt"), "theirs\n").unwrap();
    let path = |name: &str| other.join(name).display().to_string();
    fixture.svn(&["delete", &path("gone")]);
    fixture.svn(&["propset", "color", "blue", &path("docs")]);
    fixture.commit_other();

    fixture.write("src/merges@2x.txt", &LINES.replace("9\n", "mine\n"));
    fixture.write("src/fights.txt", &LINES.replace("1\n", "mine\n"));
    fixture.write("in the way.txt", "mine\n");
    fixture
}

#[test]
fn a_preview_says_what_comes_and_what_it_meets() {
    let fixture = behind();
    let incoming = ask(&fixture);
    assert_eq!(incoming.revision, 2);
    assert!(!incoming.externals);
    let found: Vec<_> = incoming
        .items
        .iter()
        .map(|i| (i.change.path.as_str(), i.change.kind, i.meets))
        .collect();
    use ChangeKind::*;
    assert_eq!(
        found,
        [
            ("docs", Properties, Meets::Nothing),
            ("gone", Deleted, Meets::Nothing),
            ("in the way.txt", Added, Meets::Conflict),
            ("naïve.txt", Modified, Meets::Nothing),
            ("new & more", Added, Meets::Nothing),
            ("new & more/in it", Added, Meets::Nothing),
            ("new & more/in it/50% é@1.txt", Added, Meets::Nothing),
            ("src/fights.txt", Modified, Meets::Edits),
            ("src/merges@2x.txt", Modified, Meets::Edits),
            ("src/plain.txt", Modified, Meets::Nothing),
        ]
    );
    let merges = client().merges(&fixture.wc, &incoming, &Cancel::default());
    assert_eq!(
        merges.unwrap(),
        [
            ("src/fights.txt".to_owned(), false),
            ("src/merges@2x.txt".to_owned(), true),
        ]
    );
    // Asking changed nothing.
    assert_eq!(ask(&fixture), incoming);
    assert_eq!(fixture.read("src/plain.txt"), LINES);
}

#[test]
fn a_preview_shows_each_diff_without_local_changes() {
    let fixture = behind();
    let incoming = ask(&fixture);
    let svn = client();
    let diff = |path: &str| {
        let item = incoming.items.iter().find(|i| i.change.path == path);
        svn.incoming_diff(&fixture.wc, item.unwrap(), 2, &Cancel::default())
            .unwrap()
    };
    let theirs = LINES.replace("1\n", "theirs\n");
    assert_eq!(diff("src/merges@2x.txt"), text(LINES, &theirs));
    assert_eq!(diff("naïve.txt"), text(LINES, &theirs));
    assert_eq!(diff("new & more/in it/50% é@1.txt"), text("", "new\n"));
    assert_eq!(diff("in the way.txt"), text("", "theirs\n"));
    assert_eq!(diff("new & more"), Diff::Notice("Added folder".to_owned()));
    assert_eq!(diff("gone"), Diff::Notice("Deleted folder".to_owned()));
    let Diff::Properties(properties) = diff("docs") else {
        panic!("no properties")
    };
    assert!(properties.contains("+blue"), "{properties}");
}

#[test]
fn an_update_brings_what_was_shown_and_keeps_local_work() {
    let fixture = behind();
    let incoming = ask(&fixture);
    // This came after the preview, so it has to wait.
    let other = fixture.other();
    fs::write(other.join("src/plain.txt"), "later\n").unwrap();
    fixture.commit_other();

    let updated = update(&fixture, ".", &incoming).unwrap();
    assert_eq!(
        updated,
        Updated {
            conflicts: 2,
            skipped: 0
        }
    );
    let theirs = LINES.replace("1\n", "theirs\n");
    assert_eq!(fixture.read("src/plain.txt"), theirs);
    assert_eq!(
        fixture.read("src/merges@2x.txt"),
        theirs.replace("9\n", "mine\n")
    );
    assert_eq!(
        fixture.read("src/fights.txt.mine"),
        LINES.replace("1\n", "mine\n")
    );
    assert_eq!(fixture.read("in the way.txt"), "mine\n");
    assert!(!fixture.wc.join("gone").exists());

    let next = ask(&fixture);
    assert_eq!(next.revision, 3);
    assert_eq!(next.items.len(), 1);
}

#[test]
fn one_folder_updates_alone_even_a_new_one() {
    let fixture = behind();
    update(&fixture, "src", &ask(&fixture)).unwrap();
    assert!(fixture.wc.join("gone").exists());
    assert_ne!(fixture.read("src/plain.txt"), LINES);

    update(&fixture, "new & more/in it", &ask(&fixture)).unwrap();
    assert_eq!(fixture.read("new & more/in it/50% é@1.txt"), "new\n");
    assert!(fixture.wc.join("gone").exists());
}

#[test]
fn an_old_preview_never_takes_newer_files_back() {
    let fixture = behind();
    let incoming = ask(&fixture);
    // Committed after the preview: revision 3 here, and the preview is of 2.
    fixture.write("docs/note.txt", "newer\n");
    fixture.svn(&["commit", "-m", "mine", "docs/note.txt"]);
    let error = update(&fixture, ".", &incoming).unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Changed);
    assert_eq!(fixture.read("docs/note.txt"), "newer\n");
    assert_eq!(fixture.read("src/plain.txt"), LINES);
    update(&fixture, ".", &ask(&fixture)).unwrap();
    assert_eq!(fixture.read("docs/note.txt"), "newer\n");
}

#[test]
fn an_unresolved_conflict_is_left_out() {
    let fixture = behind();
    update(&fixture, ".", &ask(&fixture)).unwrap();
    let other = fixture.other();
    fs::write(other.join("src/fights.txt"), "again\n").unwrap();
    fixture.commit_other();
    let incoming = ask(&fixture);
    assert_eq!(incoming.items[0].meets, Meets::Unresolved);
    let updated = update(&fixture, ".", &incoming).unwrap();
    assert_eq!(updated.skipped, 1);
}

#[test]
fn a_stopped_update_is_cleaned_up_and_can_go_on() {
    let fixture = Fixture::empty();
    fixture.write("mine.txt", "one\n");
    fixture.commit_all();
    fixture.write("mine.txt", "edited\n");
    fixture.commit_many(40);
    let incoming = ask(&fixture);
    let all = incoming.items.len();

    let (cancel, last) = (Cancel::default(), Cell::new(0));
    let result = client().update(&fixture.wc, ".", &incoming, &cancel, &|progress| {
        last.set(progress.done);
        if progress.done == 100 {
            cancel.cancel();
        }
    });
    assert_eq!(result.unwrap_err().problem, UpdateProblem::Stopped);
    assert!((100..all).contains(&last.get()), "{} of {all}", last.get());

    // It is not locked, nothing local was lost, and the rest can still come.
    let rest = ask(&fixture);
    assert!(!rest.items.is_empty() && rest.items.len() < all);
    assert_eq!(fixture.read("mine.txt"), "edited\n");
    update(&fixture, ".", &rest).unwrap();
    assert!(ask(&fixture).items.is_empty());
    assert_eq!(fixture.svn(&["status"]).trim(), "M       mine.txt");
}

#[test]
fn a_cancelled_preview_does_not_run() {
    let fixture = Fixture::empty();
    let cancel = Cancel::default();
    cancel.cancel();
    assert!(client().incoming(&fixture.wc, &cancel).is_err());
}

#[test]
fn a_server_that_wants_a_sign_in_or_is_gone_is_explained() {
    let fixture = Fixture::empty();
    let settings = fixture.repository().join("conf");
    fs::write(
        settings.join("svnserve.conf"),
        "[general]\nanon-access = none\nauth-access = write\npassword-db = passwd\n",
    )
    .unwrap();
    fs::write(settings.join("passwd"), "[users]\ntester = for-tests\n").unwrap();
    let server = Server::start(&fixture.repository());
    let url = format!("svn://127.0.0.1:{}/", server.port);
    let sign_in = ["--username", "tester", "--password", "for-tests"];
    let mut relocate = vec!["relocate", "--no-auth-cache", &url];
    relocate.extend(sign_in);
    fixture.svn(&relocate);

    let ask = || client().incoming(&fixture.wc, &Cancel::default());
    assert_eq!(
        ask().unwrap_err().problem,
        UpdateProblem::Authentication,
        "{:?}",
        ask()
    );
    drop(server);
    assert_eq!(ask().unwrap_err().problem, UpdateProblem::Network);
}

#[test]
fn stopping_removes_only_what_the_update_left_behind() {
    let fixture = Fixture::empty();
    let other = fixture.other();
    // They come last, after the many folders.
    fs::write(other.join("z same.txt"), "text\n").unwrap();
    fs::write(other.join("z taken.txt"), "theirs\n").unwrap();
    fs::write(other.join("z was here.txt"), "theirs\n").unwrap();
    fixture.commit_many(60);
    fixture.write("z was here.txt", "theirs\n");
    let incoming = ask(&fixture);

    let cancel = Cancel::default();
    let result = client().update(&fixture.wc, ".", &incoming, &cancel, &|progress| {
        if progress.done == 1 {
            // As when `svn` ends after it wrote a file and before it recorded it.
            fixture.write("z same.txt", "text\n");
            fixture.write("z taken.txt", "mine\n");
            cancel.cancel();
        }
    });
    let error = result.unwrap_err();
    assert_eq!(error.problem, UpdateProblem::LeftBehind);
    assert_eq!(error.detail, "z taken.txt");
    assert!(!fixture.wc.join("z same.txt").exists());
    assert_eq!(fixture.read("z taken.txt"), "mine\n");
    // It was there before the update, so it is the user's, whatever is in it.
    assert_eq!(fixture.read("z was here.txt"), "theirs\n");
}

#[test]
fn stopping_anywhere_leaves_no_conflicts() {
    thread::scope(|scope| {
        for at in [31, 160, 291, 434] {
            scope.spawn(move || {
                let fixture = Fixture::empty();
                fixture.commit_many(40);
                let cancel = Cancel::default();
                let incoming = ask(&fixture);
                let result = client().update(&fixture.wc, ".", &incoming, &cancel, &|progress| {
                    if progress.done == at {
                        cancel.cancel();
                    }
                });
                assert_eq!(result.unwrap_err().problem, UpdateProblem::Stopped);
                update(&fixture, ".", &ask(&fixture)).unwrap();
                assert_eq!(fixture.svn(&["status"]), "");
            });
        }
    });
}
