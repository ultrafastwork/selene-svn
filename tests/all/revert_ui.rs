//! Reverting and undoing in the real UI, headless, over real working copies.

use std::{
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::common::Fixture;
use nsh_core::{
    geometry::{point, px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::{DragOptions, Headless};
use tempfile::TempDir;

/// Ultra SVN with `fixture` open, and the folder with its settings.
fn start(fixture: &Fixture) -> (Headless, TempDir) {
    let support = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(ultra_svn::root(Some(crate::common::settings())));
    config.support_dir = Some(support.path().to_path_buf());
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(900.0));
    let mut app = Headless::start(config).unwrap();
    app.on_open_dialog(vec![fixture.wc.clone()]).unwrap();
    app.press("Open folder").unwrap();
    (app, support)
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(20))
        .unwrap();
}

/// The kept folders.
fn kept(support: &TempDir) -> Vec<PathBuf> {
    let folder = support.path().join("app.ultra.svn").join("kept");
    let entries = fs::read_dir(folder).into_iter().flatten();
    entries.map(|entry| entry.unwrap().path()).collect()
}

fn text(changes: &[(usize, &str)]) -> String {
    (1..=30)
        .map(|at| {
            let new = changes.iter().find(|(line, _)| *line == at);
            new.map_or_else(|| format!("line {at}\n"), |(_, new)| (*new).to_owned())
        })
        .collect()
}

const CHANGED: &[(usize, &str)] = &[
    (3, "LINE 3\n"),
    (20, "line 20\nnew one\nnew two\nnew three\n"),
];

/// `a.txt` with two blocks, and `z.txt` with one.
fn fixture() -> Fixture {
    let fixture = Fixture::empty();
    fixture.write("a.txt", &text(&[]));
    fixture.write("z.txt", "old\n");
    fixture.commit_all();
    fixture.write("a.txt", &text(CHANGED));
    fixture.write("z.txt", "new\n");
    fixture
}

#[test]
fn a_file_goes_back_and_undo_brings_it_again() {
    let fixture = fixture();
    let (mut app, support) = start(&fixture);
    wait(&mut app, "Revert file");
    app.press("id:revert").unwrap();
    wait(&mut app, "Reverted a.txt");
    assert_eq!(fixture.read("a.txt"), text(&[]));
    // On to the next change.
    wait(&mut app, "1 change");
    app.wait_for("label:z.txt, Modified").unwrap();
    let [folder] = kept(&support).try_into().unwrap();
    assert_eq!(
        fs::read_to_string(folder.join("a.txt")).unwrap(),
        text(CHANGED)
    );

    app.press("id:undo").unwrap();
    wait(&mut app, "Brought back a.txt");
    assert_eq!(fixture.read("a.txt"), text(CHANGED));
    wait(&mut app, "2 changes");
    assert!(!app.screen().matches("id:undo").unwrap());
    app.press("id:hide-reverted").unwrap();
    app.wait_for_gone("id:reverted", Duration::from_secs(5))
        .unwrap();
}

#[test]
fn blocks_go_back_one_by_one_and_ctrl_z_undoes_them() {
    let fixture = fixture();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "label:Revert the block at line 3");
    app.press("label:Revert the block at line 3").unwrap();
    wait(&mut app, "Reverted 1 line in a.txt");
    assert_eq!(fixture.read("a.txt"), text(&CHANGED[1..]));
    // The file stays in view, with what is left of it.
    wait(&mut app, "label:Revert the block at line 21");
    app.wait_for("−0").unwrap();
    app.press("label:Revert the block at line 21").unwrap();
    wait(&mut app, "Reverted 3 lines in a.txt");
    assert_eq!(fixture.read("a.txt"), text(&[]));
    wait(&mut app, "1 change");

    app.press_key("mod+z").unwrap();
    wait(&mut app, "Brought back 3 lines in a.txt");
    assert_eq!(fixture.read("a.txt"), text(&CHANGED[1..]));
    app.press_key("mod+z").unwrap();
    wait(&mut app, "Brought back 1 line in a.txt");
    assert_eq!(fixture.read("a.txt"), text(CHANGED));
    // There is nothing more to undo.
    app.press_key("mod+z").unwrap();
    assert_eq!(fixture.read("a.txt"), text(CHANGED));
}

#[test]
fn selected_lines_go_back_in_both_layouts() {
    for layout in ["Split", "Unified"] {
        let fixture = fixture();
        let (mut app, _support) = start(&fixture);
        wait(&mut app, "label:Revert the block at line 21");
        app.press(layout).unwrap();
        // Lines that didn't change have no button.
        app.press("id:diff-line:new:19").unwrap();
        assert!(!app.screen().matches("id:revert-lines").unwrap());
        let down = point(px(0.0), px(20.0));
        app.drag("id:diff-line:new:22", down, DragOptions::default())
            .unwrap();
        app.wait_for("Revert 2 lines").unwrap();
        app.press("id:revert-lines").unwrap();
        wait(&mut app, "Reverted 2 lines in a.txt");
        let left = [CHANGED[0], (20, "line 20\nnew one\n")];
        assert_eq!(fixture.read("a.txt"), text(&left), "{layout}");
        // An old line brings the one beside it back.
        app.press("id:diff-line:old:3").unwrap();
        app.wait_for("Revert 1 line").unwrap();
        app.press("id:revert-lines").unwrap();
        wait(&mut app, "Reverted 1 line in a.txt");
        assert_eq!(fixture.read("a.txt"), text(&left[1..]), "{layout}");
    }
}

#[test]
fn a_file_that_changed_meanwhile_stays() {
    let fixture = fixture();
    let (mut app, support) = start(&fixture);
    wait(&mut app, "label:Revert the block at line 3");
    fixture.write("a.txt", "typed elsewhere\n");
    app.press("label:Revert the block at line 3").unwrap();
    wait(
        &mut app,
        "a.txt changed since it was shown here, so nothing was reverted.",
    );
    assert_eq!(fixture.read("a.txt"), "typed elsewhere\n");
    assert!(kept(&support).is_empty());
    // It shows as it is now.
    wait(&mut app, "+1");
    fixture.write("a.txt", "and once more\n");
    app.press("id:revert").unwrap();
    app.wait_for("id:reverted").unwrap();
    assert_eq!(fixture.read("a.txt"), "and once more\n");
}

#[test]
fn an_undo_that_would_overwrite_is_refused() {
    let fixture = fixture();
    let (mut app, support) = start(&fixture);
    wait(&mut app, "label:Revert the block at line 3");
    app.press("label:Revert the block at line 3").unwrap();
    wait(&mut app, "Reverted 1 line in a.txt");
    wait(&mut app, "label:z.txt, Modified");
    app.press("label:z.txt, Modified").unwrap();
    wait(&mut app, "label:Revert the block at line 1");
    app.press("label:Revert the block at line 1").unwrap();
    wait(&mut app, "Reverted 1 line in z.txt");
    fixture.write("z.txt", "later\n");
    app.press("id:undo").unwrap();
    wait(
        &mut app,
        "z.txt changed after the revert, so nothing was written.",
    );
    assert_eq!(fixture.read("z.txt"), "later\n");
    assert!(app.shows("Show it") && !app.shows("Try again"));
    assert_eq!(kept(&support).len(), 2);
    // The one before it is still there.
    app.press_key("mod+z").unwrap();
    wait(&mut app, "Brought back 1 line in a.txt");
    assert_eq!(fixture.read("a.txt"), text(CHANGED));
}

#[test]
fn a_file_in_use_can_be_tried_again() {
    let fixture = fixture();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:revert");
    app.press("id:revert").unwrap();
    wait(&mut app, "Reverted a.txt");
    let mut options = fs::OpenOptions::new();
    let held = options.read(true).share_mode(1);
    let held = held.open(fixture.wc.join("a.txt")).unwrap();
    app.press("id:undo").unwrap();
    wait(
        &mut app,
        "Another program is using a.txt, so nothing was written.",
    );
    drop(held);
    app.press("Try again").unwrap();
    wait(&mut app, "Brought back a.txt");
    assert_eq!(fixture.read("a.txt"), text(CHANGED));
}

#[test]
fn a_reverted_addition_is_not_committed_by_surprise() {
    let fixture = fixture();
    fixture.write("new.txt", "new\n");
    fixture.svn(&["add", "new.txt"]);
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "3 changes");
    app.press("label:Select all changes shown").unwrap();
    app.wait_for("Commit 3 changes").unwrap();
    app.press("label:new.txt, Added").unwrap();
    wait(&mut app, "id:revert");
    app.press("id:revert").unwrap();
    wait(&mut app, "Reverted new.txt");
    wait(&mut app, "label:new.txt, Unversioned");
    app.wait_for("Commit 2 changes").unwrap();
    assert_eq!(fixture.read("new.txt"), "new\n");
    app.press("id:undo").unwrap();
    wait(&mut app, "label:new.txt, Added");
    app.wait_for("Commit 3 changes").unwrap();
}

#[test]
fn only_what_can_go_back_has_buttons() {
    let fixture = Fixture::new();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "9 changes");
    let has = |app: &Headless, what: &str| app.screen().matches(what).unwrap();
    for (row, shown, whole, block) in [
        ("naïve 日本.txt, Unversioned", "Unversioned", false, false),
        ("added.txt, Added", "Added", true, false),
        ("data.bin, Modified", "Binary file", true, false),
        ("gone.txt, Deleted", "Deleted", true, false),
        (
            "props@1.txt, Properties changed",
            "Properties changed",
            true,
            false,
        ),
        ("src/main.rs, Modified", "−1", true, true),
    ] {
        app.press(&format!("label:{row}")).unwrap();
        wait(&mut app, shown);
        assert_eq!(has(&app, "id:revert"), whole, "{row}");
        assert_eq!(has(&app, "id:revert-block"), block, "{row}");
    }
    app.press("label:props@1.txt, Properties changed").unwrap();
    wait(&mut app, "Revert properties");
    app.press("id:tab-incoming").unwrap();
    app.wait_for_gone("id:revert", Duration::from_secs(5))
        .unwrap();
}

#[test]
fn undo_in_a_text_box_is_the_boxes_own() {
    let fixture = fixture();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:revert");
    app.press("id:revert").unwrap();
    wait(&mut app, "Reverted a.txt");
    app.type_text("id:message", "words").unwrap();
    app.press_key("mod+z").unwrap();
    assert_eq!(fixture.read("a.txt"), text(&[]));
    assert!(app.shows("Reverted a.txt"));
}

#[test]
fn another_folder_starts_afresh() {
    let (one, two) = (fixture(), fixture());
    let (mut app, _support) = start(&one);
    wait(&mut app, "id:revert");
    app.press("id:revert").unwrap();
    wait(&mut app, "Reverted a.txt");
    let open = |app: &mut Headless, folder: &Path| {
        app.on_open_dialog(vec![folder.to_path_buf()]).unwrap();
        app.press("Open…").unwrap();
    };
    open(&mut app, &two.wc);
    wait(&mut app, "2 changes");
    assert!(!app.screen().matches("id:reverted").unwrap());
    app.press_key("mod+z").unwrap();
    assert_eq!(one.read("a.txt"), text(&[]));
}

#[test]
fn the_window_waits_for_a_revert() {
    let fixture = fixture();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:revert");
    app.press("id:revert").unwrap();
    app.press_window_close("main").unwrap();
    // Closing doesn't cut it off. How long it takes depends on the computer.
    let start = Instant::now();
    while fixture.read("a.txt") != text(&[]) {
        assert!(start.elapsed() < Duration::from_secs(10), "not reverted");
        app.idle(Duration::from_millis(50)).unwrap();
    }
}
