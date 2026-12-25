//! The log in the real UI, headless, over a real working copy.

use std::{fs, path::Path, time::Duration};

use crate::common::Fixture;
use crate::common::server::{Relay, Server};
use nsh_core::{
    geometry::{px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

fn open(folder: &Path) -> Headless {
    let mut config = EngineConfig::new(ultra_svn::root(Some(crate::common::settings())));
    config.support_dir = None;
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(780.0));
    let mut app = Headless::start(config).unwrap();
    app.on_open_dialog(vec![folder.to_path_buf()]).unwrap();
    app.press("Open folder").unwrap();
    wait(&mut app, "id:tab-log");
    app
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(20))
        .unwrap();
}

/// Two files: 1 adds them, 2 edits both, 3 renames one of them.
fn history() -> Fixture {
    let fixture = Fixture::empty();
    let commit = |message: &str| {
        fixture.svn(&["commit", "-m", message]);
        fixture.svn(&["update"]);
    };
    fs::create_dir(fixture.wc.join("src")).unwrap();
    fixture.write("src/a.txt", "one\n");
    fixture.write("note.txt", "note\n");
    fixture.svn(&["add", "src", "note.txt"]);
    commit("Start");
    fixture.write("src/a.txt", "one\ntwo\nthree\n");
    fixture.write("note.txt", "other\n");
    commit("Edit both\n\nBecause they were short");
    fixture.svn(&["move", "src/a.txt", "src/b.txt"]);
    fixture.write("src/b.txt", "one\ntwo\nthree\nfour\n");
    commit("Rename");
    fixture
}

#[test]
fn the_log_shows_each_revision_with_its_files_and_diffs() {
    let fixture = history();
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "3 revisions");
    // The newest one shows without a press.
    wait(&mut app, "2 changes in r3");
    app.wait_for("Moved from src/a.txt in r3").unwrap();
    app.wait_for("+1").unwrap();

    app.press("label:Revision 2, Edit both").unwrap();
    wait(&mut app, "2 changes in r2");
    app.wait_for("Because they were short").unwrap();
    app.wait_for("label:In revision note.txt, Modified")
        .unwrap();
    app.press("label:In revision src/a.txt, Modified").unwrap();
    app.wait_for("Modified in r2").unwrap();
    app.wait_for("+2").unwrap();
    // It only reads.
    assert!(!app.shows("Revert file") && !app.shows("Revert"));

    app.press("id:tab-changes").unwrap();
    app.wait_for("0 changes").unwrap();
    assert_eq!(fixture.svn(&["status"]), "");
}

#[test]
fn a_new_revision_shows_after_refresh() {
    let fixture = history();
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "3 revisions");
    app.press("label:Revision 1, Start").unwrap();
    wait(&mut app, "3 changes in r1");
    fixture.commit_elsewhere("note.txt", "theirs\n");
    app.press("Refresh").unwrap();
    wait(&mut app, "4 revisions");
    // The one that was picked stays.
    app.wait_for("3 changes in r1").unwrap();
}

#[test]
fn a_server_that_does_not_answer_can_be_asked_for_the_log_again() {
    let fixture = history();
    let away = fixture.repository().with_file_name("away");
    fs::rename(fixture.repository(), &away).unwrap();
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "Ultra SVN can't show the log");
    app.press("id:tab-changes").unwrap();
    app.wait_for("0 changes").unwrap();
    fs::rename(&away, fixture.repository()).unwrap();
    app.press("id:tab-log").unwrap();
    wait(&mut app, "3 revisions");

    // Away again: what was read stays.
    fs::rename(fixture.repository(), &away).unwrap();
    app.press("Refresh").unwrap();
    wait(&mut app, "id:log-more-error");
    app.wait_for("3 revisions, back to r1").unwrap();
    fs::rename(&away, fixture.repository()).unwrap();
}

#[test]
fn an_empty_repository_says_so() {
    let fixture = Fixture::empty();
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "No revisions yet");
}

#[test]
fn a_long_log_comes_in_parts() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "0");
    fixture.commit_all();
    fixture.load_revisions(250);
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "200 revisions, back to r52");
    app.press("id:more-log").unwrap();
    wait(&mut app, "251 revisions");
    assert!(!app.shows("Load 200 more"));
}

#[test]
fn a_slow_log_can_be_stopped_and_goes_on_later() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "0");
    fixture.commit_all();
    fixture.load_revisions(250);
    let server = Server::start(&fixture.repository());
    let relay = Relay::to(&server);
    fixture.svn(&["relocate", &format!("svn://127.0.0.1:{}/", relay.port)]);
    let mut app = open(&fixture.wc);
    relay.hold();
    app.press("id:tab-log").unwrap();
    // Some of it shows before the rest is there.
    app.wait_until("some revisions", Duration::from_secs(20), |s| {
        s.texts().iter().any(|t| t.contains("revisions, back to"))
    })
    .unwrap();
    app.press("id:stop-log").unwrap();
    wait(&mut app, "id:more-log");
    assert!(!app.shows("200 revisions, back to r52"));
    relay.release();
    app.press("id:more-log").unwrap();
    app.wait_until("the next part", Duration::from_secs(20), |s| {
        s.shows("Load 200 more") || s.shows("251 revisions")
    })
    .unwrap();
}

#[test]
fn the_log_of_one_file_opens_from_its_diff() {
    let fixture = history();
    fixture.write("src/b.txt", "changed\n");
    let mut app = open(&fixture.wc);
    app.wait_for("Revert file").unwrap();
    app.press("id:log-of-this").unwrap();
    wait(&mut app, "3 revisions");
    app.press("label:Revision 2, Edit both").unwrap();
    // The one it was then, though another file comes first.
    wait(&mut app, "Modified in r2");
    app.wait_for("src/a.txt").unwrap();
    app.wait_for("+2").unwrap();
    // That is what shows already.
    assert!(!app.shows("id:log-of-this"));

    app.press("label:In revision note.txt, Modified").unwrap();
    wait(&mut app, "id:log-of-this");
    app.press("id:log-of-this").unwrap();
    wait(&mut app, "2 revisions");
    app.wait_for("^/note.txt").unwrap();
}

#[test]
fn any_file_or_folder_can_be_chosen() {
    let fixture = history();
    fixture.write("new.txt", "new\n");
    let mut app = open(&fixture.wc);
    app.press("id:tab-log").unwrap();
    wait(&mut app, "3 revisions");

    let mut choose = |what: &str, path: &Path, then: &str| {
        app.on_open_dialog(vec![path.to_path_buf()]).unwrap();
        app.press("id:log-place").unwrap();
        app.press(what).unwrap();
        wait(&mut app, then);
    };
    choose(
        "Choose a file…",
        &fixture.wc.join("note.txt"),
        "2 revisions",
    );
    choose("Choose a folder…", &fixture.wc.join("src"), "3 revisions");
    choose(
        "Choose a file…",
        &fixture.wc.join("new.txt"),
        "No history yet",
    );
    choose(
        "Choose a file…",
        &fixture.repository().join("format"),
        "That is somewhere else",
    );
    app.press("id:log-place").unwrap();
    app.press("Whole working copy").unwrap();
    wait(&mut app, "3 revisions");
}

#[test]
fn a_file_that_is_gone_from_the_server_says_so() {
    let fixture = history();
    let other = fixture.other();
    fixture.svn(&["delete", &other.join("note.txt").display().to_string()]);
    fixture.commit_other();
    fixture.write("note.txt", "mine\n");
    let mut app = open(&fixture.wc);
    app.wait_for("Revert file").unwrap();
    app.press("id:log-of-this").unwrap();
    wait(&mut app, "2 revisions");
    app.wait_for("This is gone from the newest revision. The log begins at r3.")
        .unwrap();
}
