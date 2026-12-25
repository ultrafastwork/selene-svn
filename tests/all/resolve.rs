//! Resolving conflicts in the real UI, headless, over real working copies.

use std::{fs, os::windows::fs::OpenOptionsExt, path::Path, time::Duration};

use crate::common::Fixture;
use nsh_core::{
    geometry::{px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DialogAnswer, Headless};

/// Starts Ultra SVN with its settings in `support`, and opens `fixture`.
fn start(fixture: &Fixture, support: Option<&Path>) -> Headless {
    let mut config = EngineConfig::new(ultra_svn::root(Some(crate::common::settings())));
    config.support_dir = support.map(Path::to_path_buf);
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(900.0));
    let mut app = Headless::start(config).unwrap();
    app.answer_dialogs_myself();
    app.on_open_dialog(vec![fixture.wc.clone()]).unwrap();
    app.press("Open folder").unwrap();
    app
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(20))
        .unwrap();
}

fn ready(app: &Headless) -> bool {
    app.screen().enabled("id:resolve").unwrap()
}

/// `a.txt` with two conflicts, and one change of theirs that merged by itself. Then
/// `z.txt` with one.
fn fixture() -> Fixture {
    let fixture = Fixture::empty();
    let text = |one: &str, two: &str, last: &str| {
        format!("start\n{one}\nb\nc\nd\ne\nf\n{two}\ng\nh\ni\nj\n{last}\n")
    };
    fixture.write("a.txt", &text("one", "two", "last"));
    fixture.write("z.txt", "old\n");
    fixture.commit_all();
    let other = fixture.other();
    fs::write(
        other.join("a.txt"),
        text("their one", "their two", "their last"),
    )
    .unwrap();
    fs::write(other.join("z.txt"), "their z\n").unwrap();
    fixture.commit_other();
    fixture.write("a.txt", &text("my one", "my two", "last"));
    fixture.write("z.txt", "my z\n");
    fixture.svn(&["update", "--accept", "postpone"]);
    fixture
}

fn result(one: &str, two: &str) -> String {
    format!("start\n{one}\nb\nc\nd\ne\nf\n{two}\ng\nh\ni\nj\ntheir last\n")
}

#[test]
fn each_conflict_is_decided_by_itself() {
    let (fixture, support) = (fixture(), tempfile::tempdir().unwrap());
    let before = fixture.read("a.txt");
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "2 conflicts. Everything else is merged.");
    app.wait_for("Theirs, r2").unwrap();
    app.wait_for("Before both:\none").unwrap();
    app.wait_for("2 conflicts left to decide").unwrap();
    assert!(!ready(&app));

    app.press("id:mine-1").unwrap();
    app.wait_for("1 conflict left to decide").unwrap();
    assert!(!ready(&app));
    app.press("id:swapped-2").unwrap();
    app.wait_for("Everything is decided").unwrap();
    // Nothing is written before the user says so.
    assert_eq!(fixture.read("a.txt"), before);

    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved a.txt");
    assert_eq!(fixture.read("a.txt"), result("my one", "their two\nmy two"));
    wait(&mut app, "label:a.txt, Modified");
    assert!(!fixture.wc.join("a.txt.mine").exists());

    // The versions from before are in the folder for settings, here.
    let kept = support.path().join("app.ultra.svn").join("kept");
    let folder = fs::read_dir(kept).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read_to_string(folder.join("a.txt")).unwrap(), before);

    app.press("Next conflict").unwrap();
    wait(&mut app, "1 conflict. Everything else is merged.");
    assert!(!app.shows("Resolved a.txt"));
    app.press("id:theirs-1").unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved z.txt");
    assert_eq!(fixture.read("z.txt"), "their z\n");
    assert!(!app.shows("Next conflict"));
}

#[test]
fn the_result_can_be_typed_in() {
    let (fixture, support) = (fixture(), tempfile::tempdir().unwrap());
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "2 conflicts left to decide");
    app.press("All mine").unwrap();
    app.wait_for("Everything is decided").unwrap();
    app.type_text("id:result", "typed ").unwrap();
    // Undone, the choices are open again, and done again they are not.
    for _ in 0.."typed ".len() + 1 {
        if !app.shows("2 conflicts left to decide") {
            app.press_key("mod+z").unwrap();
        }
    }
    app.wait_for("2 conflicts left to decide").unwrap();
    app.press_key("mod+y").unwrap();
    app.wait_for("Everything is decided").unwrap();
    app.type_text("id:result", "typed ").unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved a.txt");
    let now = fixture.read("a.txt");
    assert!(now.contains("typed "), "{now}");
    assert_eq!(now.replace("typed ", ""), result("my one", "my two"));
}

#[test]
fn choices_stay_while_another_file_is_looked_at() {
    let (fixture, support) = (fixture(), tempfile::tempdir().unwrap());
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "2 conflicts left to decide");
    app.press("id:mine-1").unwrap();
    app.wait_for("1 conflict left to decide").unwrap();
    app.press("label:z.txt, Conflicted").unwrap();
    wait(&mut app, "1 conflict. Everything else is merged.");
    app.press("label:a.txt, Conflicted").unwrap();
    wait(&mut app, "2 conflicts. Everything else is merged.");
    app.press("Refresh").unwrap();
    app.press("id:theirs-2").unwrap();
    app.wait_for("Everything is decided").unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved a.txt");
    assert_eq!(fixture.read("a.txt"), result("my one", "their two"));
}

#[test]
fn a_file_that_changed_meanwhile_is_not_overwritten() {
    let (fixture, support) = (fixture(), tempfile::tempdir().unwrap());
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "2 conflicts left to decide");
    app.press("All both").unwrap();
    app.wait_for("Everything is decided").unwrap();
    fixture.write("a.txt", "typed elsewhere\n");
    app.press("id:resolve").unwrap();
    wait(&mut app, "id:stale");
    assert!(!ready(&app));
    assert_eq!(fixture.read("a.txt"), "typed elsewhere\n");

    // Read again, it is that text, and only has to be marked.
    app.press("Load it again").unwrap();
    wait(&mut app, "In conflict, with no marks in the text");
    assert!(!app.shows("id:stale"));
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved a.txt");
    assert_eq!(fixture.read("a.txt"), "typed elsewhere\n");
}

#[test]
fn a_file_in_use_is_explained_and_can_be_tried_again() {
    let (fixture, support) = (fixture(), tempfile::tempdir().unwrap());
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "2 conflicts left to decide");
    app.press("All theirs").unwrap();
    let open = fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(fixture.wc.join("a.txt"))
        .unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "id:resolve-error");
    assert!(app.shows(
        "Another program is using this file, so nothing was written. Close it there, then try again."
    ));
    drop(open);
    app.wait_until("ready", Duration::from_secs(10), |s| {
        s.enabled("id:resolve").unwrap()
    })
    .unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved a.txt");
    assert_eq!(fixture.read("a.txt"), result("their one", "their two"));
}

#[test]
fn nothing_is_resolved_without_a_place_for_the_copies() {
    let fixture = fixture();
    let before = fixture.read("a.txt");
    let mut app = start(&fixture, None);
    wait(&mut app, "2 conflicts left to decide");
    app.press("All mine").unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "id:resolve-error");
    assert_eq!(fixture.read("a.txt"), before);
}

#[test]
fn choices_are_not_lost_without_a_question() {
    let fixture = fixture();
    let mut app = start(&fixture, None);
    wait(&mut app, "2 conflicts left to decide");
    app.press("id:mine-1").unwrap();
    app.wait_for("1 conflict left to decide").unwrap();

    app.press_window_close("main").unwrap();
    let asked = app.pending_dialog().expect("a question").title.clone();
    assert_eq!(asked.as_deref(), Some("Close Ultra SVN?"));
    app.answer_dialog(DialogAnswer::Press("Go back".into()))
        .unwrap();
    app.wait_for("1 conflict left to decide").unwrap();

    app.press("Open…").unwrap();
    app.answer_dialog(DialogAnswer::Press("Go back".into()))
        .unwrap();
    app.wait_for("1 conflict left to decide").unwrap();

    app.press_window_close("main").unwrap();
    app.answer_dialog(DialogAnswer::Press("Close".into()))
        .unwrap();
    app.wait_until("closed", Duration::from_secs(5), |s| {
        !s.shows("1 conflict left to decide")
    })
    .unwrap();
    assert_eq!(app.window_ids().unwrap(), Vec::<String>::new());
}

#[test]
fn one_of_two_binary_files_is_kept() {
    let support = tempfile::tempdir().unwrap();
    let fixture = Fixture::empty();
    fixture.write("logo.png", "\0old");
    fixture.commit_all();
    fixture.commit_elsewhere("logo.png", "\0their logo");
    fixture.write("logo.png", "\0mine");
    fixture.svn(&["update", "--accept", "postpone"]);
    let mut app = start(&fixture, Some(support.path()));
    wait(&mut app, "Which one do you want to keep?");
    app.wait_for("5 bytes").unwrap();
    app.wait_for("11 bytes").unwrap();
    assert!(!ready(&app));
    app.press("id:keep-theirs").unwrap();
    app.wait_for("Everything is decided").unwrap();
    app.press("id:resolve").unwrap();
    wait(&mut app, "Resolved logo.png");
    assert_eq!(fixture.read("logo.png"), "\0their logo");
}

#[test]
fn a_conflict_of_properties_is_left_to_other_programs() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a\n");
    fixture.commit_all();
    let other = fixture.other().join("a.txt").display().to_string();
    fixture.svn(&["propset", "color", "blue", &other]);
    fixture.commit_other();
    fixture.svn(&["propset", "color", "green", "a.txt"]);
    fixture.svn(&["update", "--accept", "postpone"]);
    let mut app = start(&fixture, None);
    wait(&mut app, "Ultra SVN can't resolve this one yet");
    app.wait_for("Its properties are in conflict.").unwrap();
    assert!(!app.shows("Mark as resolved"));
}
