//! The real UI, headless, over a real working copy.

mod common;

use std::{fs, path::Path, time::Duration};

use common::Fixture;
use nsh_core::{
    geometry::{px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

/// Starts Selene with no settings folder, so it remembers nothing.
fn start() -> Headless {
    start_with(None)
}

/// Starts Selene with its settings in `support`, which stands for `%APPDATA%`.
fn start_in(support: &Path) -> Headless {
    start_with(Some(support))
}

fn start_with(support: Option<&Path>) -> Headless {
    let mut config = EngineConfig::new(selene_svn::root());
    config.support_dir = support.map(Path::to_path_buf);
    // With real windows, as on the desktop.
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(780.0));
    Headless::start(config).unwrap()
}

fn open(app: &mut Headless, folder: &Path) {
    app.on_pick_paths(vec![folder.to_path_buf()]).unwrap();
    app.press("Open folder").unwrap();
}

#[test]
fn opens_a_working_copy_and_shows_diffs() {
    let fixture = Fixture::new();
    let mut app = start();
    app.wait_for("Open a working copy").unwrap();
    open(&mut app, &fixture.wc);

    app.wait_for("9 changes").unwrap();
    app.wait_for("wc & co").unwrap();
    app.wait_for("^/  ·  r1").unwrap();
    // The first change shows without a press.
    app.wait_for("+1").unwrap();

    app.press("label:src/main.rs, Modified").unwrap();
    app.wait_for("id:diff-path").unwrap();
    app.wait_for("−1").unwrap();
    app.press("Unified").unwrap();

    app.press("label:data.bin, Modified").unwrap();
    app.wait_for("Binary file").unwrap();

    app.press("label:props@1.txt, Properties changed").unwrap();
    app.wait_for("Properties changed").unwrap();

    fixture.write("later.txt", "later\n");
    app.press("Refresh").unwrap();
    app.wait_for("10 changes").unwrap();

    app.type_text("id:filter", "ICON").unwrap();
    app.wait_for("1 of 10 changes").unwrap();
    // Typed after the text that is there.
    app.type_text("id:filter", " nothing").unwrap();
    app.wait_for("No paths match").unwrap();
}

#[test]
fn explains_a_folder_that_is_not_a_working_copy() {
    let folder = tempfile::tempdir().unwrap();
    let mut app = start();
    open(&mut app, folder.path());
    app.wait_for("Selene can't show this").unwrap();
    assert!(app.shows(&format!(
        "{} is not a Subversion working copy.",
        folder.path().display()
    )));
}

#[test]
fn a_folder_that_did_not_open_does_not_show_the_last_ones_place() {
    let fixture = Fixture::new();
    let plain = tempfile::tempdir().unwrap();
    let mut app = start();
    open(&mut app, &fixture.wc);
    app.wait_for("^/  ·  r1").unwrap();

    app.on_pick_paths(vec![plain.path().to_path_buf()]).unwrap();
    app.press("Open…").unwrap();
    app.wait_for("Selene can't show this").unwrap();
    assert!(!app.shows("^/  ·  r1"));

    // It comes back with the folder it belongs to.
    app.on_pick_paths(vec![fixture.wc.clone()]).unwrap();
    app.press("Open…").unwrap();
    app.wait_for("^/  ·  r1").unwrap();
}

/// The names of what is in `folder`.
fn names_in(folder: &Path) -> Vec<String> {
    let entries = fs::read_dir(folder).unwrap();
    entries
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect()
}

#[test]
fn a_folder_that_opened_is_remembered_in_a_settings_folder_of_its_own() {
    let fixture = Fixture::new();
    let support = tempfile::tempdir().unwrap();
    let mut app = start_in(support.path());
    open(&mut app, &fixture.wc);
    app.wait_for("9 changes").unwrap();
    drop(app);
    // Not in `default`, which every app without an id shares.
    assert_eq!(names_in(support.path()), ["app.selene.svn"]);

    let mut app = start_in(support.path());
    app.wait_for("9 changes").unwrap();
    app.wait_for("wc & co").unwrap();
}

#[test]
fn a_folder_that_did_not_open_is_not_remembered() {
    let fixture = Fixture::new();
    let plain = tempfile::tempdir().unwrap();
    let support = tempfile::tempdir().unwrap();

    let mut app = start_in(support.path());
    open(&mut app, plain.path());
    app.wait_for("Selene can't show this").unwrap();
    drop(app);
    let mut app = start_in(support.path());
    app.wait_for("Open a working copy").unwrap();

    // Nor does it replace the last one that did.
    open(&mut app, &fixture.wc);
    app.wait_for("9 changes").unwrap();
    app.on_pick_paths(vec![plain.path().to_path_buf()]).unwrap();
    app.press("Open…").unwrap();
    app.wait_for("Selene can't show this").unwrap();
    drop(app);
    let mut app = start_in(support.path());
    app.wait_for("9 changes").unwrap();
}

/// Opens the fixture and waits for its list.
fn open_list(app: &mut Headless, fixture: &Fixture, count: &str) {
    open(app, &fixture.wc);
    app.wait_for(count).unwrap();
}

fn tick(app: &mut Headless, path: &str) {
    app.press(&format!("label:Commit {path}")).unwrap();
}

fn can_commit(app: &Headless) -> bool {
    app.screen().enabled("id:commit").unwrap()
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(20))
        .unwrap();
}

#[test]
fn commits_the_ticked_changes() {
    let fixture = Fixture::new();
    let mut app = start();
    open_list(&mut app, &fixture, "9 changes");

    // It takes a message and a tick.
    assert!(!can_commit(&app));
    app.type_text("id:message", "First line\n\nMore").unwrap();
    assert!(!can_commit(&app));
    tick(&mut app, "src/main.rs");
    app.wait_for("Commit 1 change").unwrap();
    assert!(can_commit(&app));
    // Ticking does not change which diff shows.
    assert!(app.shows("added.txt"));

    tick(&mut app, "naïve 日本.txt");
    app.wait_for("Adds 1 unversioned item. A folder is added with everything in it.")
        .unwrap();
    tick(&mut app, "missing.txt");
    app.wait_for("Deletes 1 missing item from the repository.")
        .unwrap();
    app.wait_for("3 selected").unwrap();

    app.press("id:commit").unwrap();
    wait(&mut app, "Committed revision 2");
    app.wait_for("6 changes").unwrap();
    assert_eq!(
        fixture.changed(),
        ["A /naïve 日本.txt", "D /missing.txt", "M /src/main.rs"]
    );
    assert_eq!(fixture.message(), "First line\n\nMore");
    assert_eq!(app.screen().input_text("id:message").unwrap(), Some(""));
    assert!(!can_commit(&app));
}

#[test]
fn ctrl_enter_commits_from_the_message_box() {
    let fixture = Fixture::new();
    let mut app = start();
    open_list(&mut app, &fixture, "9 changes");
    // Nothing is ticked yet, so nothing happens.
    app.type_text("id:message", "Quick").unwrap();
    app.press_key("mod+enter").unwrap();
    tick(&mut app, "data.bin");
    app.type_text("id:message", " one").unwrap();
    app.press_key("mod+enter").unwrap();
    wait(&mut app, "Committed revision 2");
    assert_eq!(fixture.message(), "Quick one");
    assert_eq!(fixture.changed(), ["M /data.bin"]);
}

#[test]
fn select_all_follows_the_filter_and_refresh_keeps_it() {
    let fixture = Fixture::new();
    let mut app = start();
    open_list(&mut app, &fixture, "9 changes");
    app.type_text("id:filter", "txt").unwrap();
    app.wait_for("7 of 9 changes").unwrap();
    app.press("id:select-all").unwrap();
    app.wait_for("7 selected").unwrap();

    app.clear("id:filter").unwrap();
    app.wait_for("9 changes").unwrap();
    app.wait_for("7 selected").unwrap();
    fixture.write("later.txt", "later\n");
    app.press("Refresh").unwrap();
    app.wait_for("10 changes").unwrap();
    // The new one is not ticked by itself.
    app.wait_for("7 selected").unwrap();

    app.type_text("id:filter", "main").unwrap();
    app.wait_for("7 ticked changes are hidden by the filter.")
        .unwrap();
    app.press("id:select-all").unwrap();
    app.wait_for("8 selected").unwrap();
    app.press("id:select-all").unwrap();
    app.wait_for("7 selected").unwrap();
}

#[test]
fn a_rejected_commit_keeps_the_message_and_the_ticks() {
    let fixture = Fixture::empty();
    fs::create_dir(fixture.wc.join("new")).unwrap();
    fixture.write("new/a.txt", "a");
    fixture.write("other.txt", "other");
    fixture.hook("pre-commit", "@echo Add a ticket number 1>&2\n@exit 1\n");
    let mut app = start();
    open_list(&mut app, &fixture, "2 changes");
    app.type_text("id:message", "Keep me").unwrap();
    tick(&mut app, "new");
    app.press("id:commit").unwrap();
    wait(&mut app, "id:commit-error");
    app.wait_for("The repository's rules rejected this commit.")
        .unwrap();
    app.wait_for("Add a ticket number").unwrap();
    assert_eq!(
        app.screen().input_text("id:message").unwrap(),
        Some("Keep me")
    );
    // The folder is added now, and so are the lines of what is in it.
    app.wait_for("3 changes").unwrap();
    app.wait_for("2 selected").unwrap();

    fixture.unhook("pre-commit");
    app.press("id:commit").unwrap();
    wait(&mut app, "Committed revision 1");
    assert_eq!(fixture.changed(), ["A /new", "A /new/a.txt"]);
}

#[test]
fn an_out_of_date_commit_is_explained() {
    let fixture = Fixture::new();
    fixture.commit_elsewhere("src/main.rs", "theirs");
    let mut app = start();
    open_list(&mut app, &fixture, "9 changes");
    app.type_text("id:message", "Mine").unwrap();
    tick(&mut app, "src/main.rs");
    app.press("id:commit").unwrap();
    wait(
        &mut app,
        "Someone committed a newer version first. Update the working copy, then commit again.",
    );
    app.wait_for("1 selected").unwrap();
}

#[test]
fn a_conflict_cannot_be_ticked() {
    let fixture = Fixture::new();
    fixture.commit_elsewhere("src/main.rs", "theirs");
    fixture.svn(&["update", "--accept", "postpone"]);
    let mut app = start();
    open(&mut app, &fixture.wc);
    app.wait_for("label:src/main.rs, Conflicted").unwrap();
    assert!(!app.screen().enabled("label:Commit src/main.rs").unwrap());
    // Selecting everything leaves it out: 7 other changes, and the 3 files
    // Subversion puts beside a conflict.
    app.wait_for("11 changes").unwrap();
    app.press("id:select-all").unwrap();
    app.wait_for("10 selected").unwrap();
}
#[test]
fn what_subversion_needs_is_named() {
    let fixture = Fixture::empty();
    fs::create_dir(fixture.wc.join("new")).unwrap();
    fixture.write("new/a.txt", "a");
    fixture.write("new/b.txt", "b");
    fixture.svn(&["add", "new"]);
    let mut app = start();
    open_list(&mut app, &fixture, "3 changes");
    tick(&mut app, "new/a.txt");
    app.wait_for("Also commits new, which the ticked changes need.")
        .unwrap();
}

#[test]
fn the_window_waits_for_a_commit() {
    let fixture = Fixture::new();
    // The commit takes a few seconds.
    fixture.hook("pre-commit", "@ping -n 4 127.0.0.1 >nul\n@exit 0\n");
    let mut app = start();
    open_list(&mut app, &fixture, "9 changes");
    app.type_text("id:message", "Slow").unwrap();
    tick(&mut app, "data.bin");
    app.press("id:commit").unwrap();
    app.wait_for("Committing…").unwrap();
    assert!(!app.screen().enabled("Refresh").unwrap());
    assert!(!app.screen().enabled("Open…").unwrap());
    app.press_window_close("main").unwrap();
    app.wait_for("Selene closes when the commit is done.")
        .unwrap();
    app.wait_until("closing", Duration::from_secs(20), |s| {
        !s.shows("Committing…")
    })
    .unwrap();
    assert_eq!(app.window_ids().unwrap(), Vec::<String>::new());
    assert_eq!(fixture.youngest(), 2);
}
