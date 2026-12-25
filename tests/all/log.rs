//! Reading histories with the real `svn`.

use std::fs;

use crate::common::server::Server;
use crate::common::{Fixture, svn_program};
use selene_svn::svn::{
    Cancel, ChangeKind, Diff, LogPart, LogSource, Revision, SvnBackend, SvnCli, SvnError,
    TouchedItems, UpdateProblem,
};

fn client() -> SvnCli {
    SvnCli::at(svn_program()).unwrap()
}

fn source(fixture: &Fixture, path: &str) -> LogSource {
    find(fixture, path).unwrap()
}

fn find(fixture: &Fixture, path: &str) -> Option<LogSource> {
    let cancel = Cancel::default();
    client().log_source(&fixture.wc, path, &cancel).unwrap()
}

fn read(source: &LogSource, after: Option<u64>, limit: usize) -> (Vec<Revision>, LogPart) {
    let mut found = Vec::new();
    let part = client()
        .log(source, after, limit, &Cancel::default(), &mut |r| {
            found.push(r);
        })
        .unwrap();
    (found, part)
}

fn numbers(source: &LogSource, after: Option<u64>, limit: usize) -> (Vec<u64>, bool) {
    let (found, part) = read(source, after, limit);
    (found.iter().map(|r| r.number).collect(), part.more)
}

fn touched(source: &LogSource, revision: u64) -> TouchedItems {
    client()
        .touched(source, revision, &Cancel::default())
        .unwrap()
}

/// The diff of the item at `path` in `revision`.
fn diff(source: &LogSource, revision: u64, path: &str) -> Diff {
    let found = touched(source, revision);
    let item = found.items.iter().find(|i| i.path == path).unwrap();
    client()
        .touched_diff(source, revision, item, &Cancel::default())
        .unwrap()
}

fn text(old: &str, new: &str) -> Diff {
    Diff::Text {
        old: old.to_owned(),
        new: new.to_owned(),
    }
}

const NAME: &str = "src/50% é@1.txt";

/// 1: start, 2: edit, 3: rename and edit, 4: copy the folder and edit in it,
/// 5: properties, 6: delete, 7: a binary file.
fn history() -> Fixture {
    let fixture = Fixture::empty();
    let commit = |message: &str| {
        fixture.svn(&["commit", "-m", message]);
        fixture.svn(&["update"]);
    };
    fs::create_dir(fixture.wc.join("src")).unwrap();
    fixture.write("src/a.txt", "one\n");
    fixture.write("id.txt", "$Id$\n");
    fixture.svn(&["add", "src", "id.txt"]);
    fixture.svn(&["propset", "svn:keywords", "Id", "id.txt"]);
    commit("Start & <go>\n\nMore about it");
    fixture.write("src/a.txt", "one\ntwo\n");
    commit("Edit");
    // The new name is taken as it is, @ and all.
    fixture.svn(&["move", "src/a.txt", NAME]);
    fixture.write(NAME, "one\ntwo\nthree\n");
    commit("Rename");
    fixture.svn(&["copy", "src", "lib"]);
    fixture.write("lib/50% é@1.txt", "one\ntwo\nthree\nlib\n");
    commit("Copy");
    fixture.svn(&["propset", "color", "blue", &format!("{NAME}@")]);
    fixture.write("id.txt", "$Id$\nmore\n");
    commit("Properties");
    fixture.svn(&["delete", &format!("{NAME}@")]);
    commit("Delete");
    fixture.write("data.bin", "a\0b");
    fixture.svn(&["add", "data.bin"]);
    commit("Binary");
    fixture
}

#[test]
fn a_history_is_read_in_parts() {
    let fixture = history();
    let all = source(&fixture, ".");
    assert!(all.folder);
    assert_eq!(numbers(&all, None, 3), (vec![7, 6, 5], true));
    assert_eq!(numbers(&all, Some(5), 3), (vec![4, 3, 2], true));
    assert_eq!(numbers(&all, Some(2), 3), (vec![1], false));
    assert_eq!(numbers(&all, None, 7), (vec![7, 6, 5, 4, 3, 2, 1], false));
    assert_eq!(numbers(&all, Some(1), 3), (vec![], false));

    let (found, _) = read(&all, Some(2), 1);
    assert_eq!(found[0].message, "Start & <go>\n\nMore about it");
    assert!(found[0].date.ends_with('Z') && !found[0].author.is_empty());
}

#[test]
fn revisions_nobody_updated_to_are_there_too() {
    let fixture = history();
    fixture.commit_elsewhere("id.txt", "theirs\n");
    let id = source(&fixture, "id.txt");
    assert_eq!(numbers(&id, None, 9), (vec![8, 5, 1], false));
}

#[test]
fn a_file_is_followed_through_renames_and_copied_folders() {
    let fixture = history();
    let lib = source(&fixture, "lib/50% é@1.txt");
    assert_eq!(lib.path, "lib/50% é@1.txt");
    assert_eq!(numbers(&lib, None, 9), (vec![4, 3, 2, 1], false));
    // It did not exist by this name, nor at all in some of them.
    assert_eq!(numbers(&lib, Some(4), 2), (vec![3, 2], true));

    let own = |revision| {
        let found = touched(&lib, revision);
        found.items[found.own.unwrap()].path.clone()
    };
    assert_eq!(own(4), "lib/50% é@1.txt");
    assert_eq!(own(3), NAME);
    assert_eq!(own(2), "src/a.txt");
    assert_eq!(own(1), "src/a.txt");

    let renamed = &touched(&lib, 3).items;
    assert_eq!(renamed[0].path, NAME);
    assert!(renamed[0].moved);
    assert_eq!(renamed[0].from.as_deref(), Some("src/a.txt"));
    assert_eq!(renamed[1].kind, ChangeKind::Deleted);
}

#[test]
fn each_change_has_its_diff() {
    let fixture = history();
    let all = source(&fixture, ".");
    let three = "one\ntwo\nthree\n";
    assert_eq!(diff(&all, 1, "src/a.txt"), text("", "one\n"));
    assert_eq!(diff(&all, 2, "src/a.txt"), text("one\n", "one\ntwo\n"));
    assert_eq!(diff(&all, 3, NAME), text("one\ntwo\n", three));
    assert_eq!(diff(&all, 3, "src/a.txt"), text("one\ntwo\n", ""));
    assert_eq!(
        diff(&all, 4, "lib"),
        Diff::Notice("Copied folder".to_owned())
    );
    // It was in the folder that was copied, under another name than now.
    assert_eq!(
        diff(&all, 4, "lib/50% é@1.txt"),
        text(three, &format!("{three}lib\n"))
    );
    // The keyword itself stays the same.
    assert_eq!(diff(&all, 5, "id.txt"), text("$Id$\n", "$Id$\nmore\n"));
    let Diff::Properties(changes) = diff(&all, 5, NAME) else {
        panic!("no properties");
    };
    assert!(changes.contains("color") && !changes.contains("===="));
    assert_eq!(diff(&all, 6, NAME), text(three, ""));
    assert_eq!(
        diff(&all, 7, "data.bin"),
        Diff::Notice("Binary file".to_owned())
    );
    assert_eq!(fixture.svn(&["status"]), "");
}

#[test]
fn a_very_large_file_is_not_compared() {
    let fixture = Fixture::empty();
    fixture.write("large.txt", &"0123456789abcde\n".repeat(530_000));
    fixture.commit_all();
    let all = source(&fixture, ".");
    assert_eq!(
        diff(&all, 1, "large.txt"),
        Diff::Notice(SvnError::TooLarge.to_string())
    );
}

#[test]
fn an_item_deleted_on_the_server_still_has_its_history() {
    let fixture = history();
    fixture.svn(&["update", "-r", "5"]);
    let gone = source(&fixture, NAME);
    let (found, part) = read(&gone, None, 2);
    assert_eq!(found.iter().map(|r| r.number).collect::<Vec<_>>(), [5, 3]);
    assert_eq!(
        part,
        LogPart {
            more: true,
            gone: true
        }
    );
    // The same from the revision that deleted it.
    let all = source(&fixture, ".");
    let item = touched(&all, 6).items.remove(0);
    let gone = all.of(&item, 6);
    assert_eq!(gone.peg, 5);
    assert_eq!(numbers(&gone, None, 9), (vec![5, 3, 2, 1], false));
}

#[test]
fn local_copies_have_the_history_of_their_source() {
    let fixture = history();
    fixture.svn(&["copy", "lib", "mine"]);
    fixture.write("mine/new.txt", "new\n");
    fixture.write("plain.txt", "plain\n");
    fixture.svn(&["add", "mine/new.txt"]);
    assert_eq!(source(&fixture, "mine").path, "lib");
    let file = source(&fixture, "mine/50% é@1.txt");
    assert_eq!(file.path, "lib/50% é@1.txt");
    assert!(!file.folder);
    // Never committed: added, and unversioned.
    assert_eq!(find(&fixture, "mine/new.txt"), None);
    assert_eq!(find(&fixture, "plain.txt"), None);
}

#[test]
fn an_empty_repository_has_an_empty_log() {
    let fixture = Fixture::empty();
    assert_eq!(numbers(&source(&fixture, "."), None, 5), (vec![], false));
}

#[test]
fn a_server_that_is_away_is_named() {
    let fixture = history();
    let server = Server::start(&fixture.repository());
    let url = format!("svn://127.0.0.1:{}/", server.port);
    fixture.svn(&["relocate", &url]);
    let all = source(&fixture, ".");
    assert_eq!(numbers(&all, None, 1), (vec![7], true));
    drop(server);
    // Where it is in the repository is known here.
    assert_eq!(source(&fixture, "."), all);
    let error = client()
        .log(&all, None, 1, &Cancel::default(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Network);
}

#[test]
fn a_server_that_wants_a_login_is_named() {
    let fixture = history();
    let conf = fixture.repository().join("conf");
    fs::write(
        conf.join("svnserve.conf"),
        "[general]\nanon-access = none\nauth-access = read\npassword-db = passwd\n",
    )
    .unwrap();
    let server = Server::start(&fixture.repository());
    let all = LogSource {
        root: format!("svn://127.0.0.1:{}", server.port),
        ..source(&fixture, ".")
    };
    let error = client()
        .log(&all, None, 1, &Cancel::default(), &mut |_| {})
        .unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Authentication);
}

#[test]
fn a_cancelled_log_ends() {
    let fixture = history();
    let cancel = Cancel::default();
    cancel.cancel();
    let all = source(&fixture, ".");
    let result = client().log(&all, None, 1, &cancel, &mut |_| {});
    assert!(result.is_err());
}
