//! Cleaning up, locks, ignoring and removing in the real UI, headless, over real working
//! copies and servers.

use std::{fs, path::PathBuf, time::Duration};

use crate::{
    common::{ANA, BEN, CAI, Fixture, client, client_of, server::Server},
    recycle::Tidy,
};
use nsh_core::{
    geometry::{px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;
use tempfile::TempDir;
use ultra_svn::svn::{Cancel, SvnBackend};

/// Ultra SVN with `fixture` open, and the folder with its settings.
fn start(fixture: &Fixture) -> (Headless, TempDir) {
    let support = tempfile::tempdir().unwrap();
    let mut config = EngineConfig::new(ultra_svn::root(Some(fixture.settings())));
    config.support_dir = Some(support.path().to_path_buf());
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(900.0));
    let mut app = Headless::start(config).unwrap();
    app.on_open_dialog(vec![fixture.wc.clone()]).unwrap();
    app.press("Open folder").unwrap();
    (app, support)
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(25))
        .unwrap();
}

fn gone(app: &mut Headless, selector: &str) {
    app.wait_for_gone(selector, Duration::from_secs(15))
        .unwrap();
}

fn menu(app: &mut Headless, item: &str) {
    app.press("id:more").unwrap();
    wait(app, item);
    app.press(item).unwrap();
}

fn sign_in(app: &mut Headless, (user, password): (&str, &str)) {
    wait(app, "id:sign-in-user");
    app.clear("id:sign-in-user").unwrap();
    app.type_text("id:sign-in-user", user).unwrap();
    app.type_text("id:sign-in-password", password).unwrap();
    app.press("id:sign-in").unwrap();
}

fn is_locked(fixture: &Fixture) -> bool {
    let status = client().look(&fixture.wc, &Cancel::default()).unwrap();
    status.locked
}

/// `a.txt` and `b.txt`, both changed.
fn changed() -> Fixture {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a\n");
    fixture.write("b.txt", "b\n");
    fixture.commit_all();
    fixture.write("a.txt", "new a\n");
    fixture.write("b.txt", "new b\n");
    fixture
}

#[test]
fn a_commit_goes_on_after_a_cleanup() {
    let fixture = changed();
    let settings = fixture.repository().join("conf/svnserve.conf");
    fs::write(settings, "[general]\nanon-access = write\n").unwrap();
    let mut halfway = fixture.update_halfway();
    halfway.cut_off();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:locked-banner");
    app.press("label:Commit b.txt").unwrap();
    app.press("label:b.txt, Modified").unwrap();
    app.type_text("id:message", "My words").unwrap();
    app.press("id:commit").unwrap();
    wait(&mut app, "id:commit-error");
    assert_eq!(
        app.screen().input_text("id:message").unwrap(),
        Some("My words")
    );
    // The button does it, so nobody is sent to another program.
    let texts = app.screen().texts();
    assert!(
        !texts.iter().any(|t| t.contains("svn cleanup")),
        "{texts:?}"
    );
    app.press("id:clean-up-and-go-on").unwrap();
    wait(&mut app, "id:committed");
    assert!(!is_locked(&fixture));
    // Only what was ticked, with its message, and the other change is still there.
    // What the update had not brought yet is still to come.
    let left = fixture.svn(&["status", "-q"]);
    assert!(
        left.contains("M       a.txt") && !left.contains("b.txt"),
        "{left}"
    );
    let log = fixture.svn(&["log", "-r", "HEAD"]);
    assert!(log.contains("My words"), "{log}");
    gone(&mut app, "id:locked-banner");
}

#[test]
fn an_update_goes_on_after_a_cleanup() {
    let fixture = changed();
    let mut halfway = fixture.update_halfway();
    halfway.cut_off();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:locked-banner");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "id:update");
    app.wait_until("an answer", Duration::from_secs(20), |s| {
        s.enabled("id:update").unwrap_or(false)
    })
    .unwrap();
    app.press("id:update").unwrap();
    wait(&mut app, "id:update-error");
    wait(&mut app, "id:clean-up-and-go-on");
    app.press("id:clean-up-and-go-on").unwrap();
    wait(&mut app, "id:updated");
    assert!(!is_locked(&fixture));
    assert_eq!(fixture.read("a.txt"), "new a\n");
}

#[test]
fn no_cleanup_while_another_svn_runs() {
    let fixture = changed();
    let mut halfway = fixture.update_halfway();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:locked-banner");
    app.press("id:clean-up").unwrap();
    wait(&mut app, "Another Subversion program is at work");
    // Escape closes it, and nothing happened.
    app.press_key("escape").unwrap();
    gone(&mut app, "id:prompt");
    assert!(is_locked(&fixture));
    halfway.cut_off();
    wait(&mut app, "id:clean-up");
    app.press("id:clean-up").unwrap();
    wait(&mut app, "Cleaned up. The working copy is in order.");
    assert!(!is_locked(&fixture));
}

#[test]
fn an_unsure_cleanup_asks_first() {
    let fixture = changed();
    let held = fs::File::open(fixture.wc.join(".svn").join("wc.db")).unwrap();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "2 changes");
    menu(&mut app, "id:menu-cleanup");
    wait(&mut app, "id:sheet-clean-up");
    app.press("id:sheet-clean-up").unwrap();
    wait(&mut app, "id:cleanup-problem");
    wait(&mut app, "Clean up anyway");
    app.press("id:sheet-cancel").unwrap();
    gone(&mut app, "id:prompt");
    assert!(!app.screen().matches("id:tool-message").unwrap());
    drop(held);
}

#[test]
fn unversioned_files_go_after_the_exact_list() {
    let fixture = changed();
    let real = fs::canonicalize(&fixture.wc).unwrap();
    let real = real.to_string_lossy().trim_start_matches("\\\\?\\").into();
    let _tidy = Tidy(real);
    fixture.svn(&["propset", "svn:ignore", "ignored.txt", "."]);
    fixture.write("ignored.txt", "x");
    fixture.write("loose.txt", "x");
    fixture.write("stays.txt", "x");
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "label:loose.txt, Unversioned");
    menu(&mut app, "id:menu-remove");
    wait(&mut app, "id:loose-list");
    wait(&mut app, "Move 2 items (2 bytes) to the Recycle Bin");
    app.press("label:Remove stays.txt, 1 bytes").unwrap();
    wait(&mut app, "Move 1 item (1 bytes) to the Recycle Bin");
    app.press("id:recycle").unwrap();
    wait(&mut app, "Moved 1 item to the Recycle Bin");
    assert!(!fixture.wc.join("loose.txt").exists());
    assert!(fixture.wc.join("stays.txt").exists());
    assert!(fixture.wc.join("ignored.txt").exists());
}

#[test]
fn ignoring_shows_the_rule_and_ctrl_z_takes_it_back() {
    let fixture = Fixture::empty();
    fixture.write("kept.txt", "x");
    fixture.commit_all();
    fixture.write("a.log", "x");
    fixture.write("b.log", "x");
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:ignore");
    app.press("id:ignore").unwrap();
    wait(&mut app, "text:svn:ignore: a.log  ·  hides 1 item now");
    wait(
        &mut app,
        "text:svn:global-ignores: *.log  ·  hides 2 items now",
    );
    app.press("id:ignore-extension").unwrap();
    app.press("id:sheet-ignore").unwrap();
    wait(&mut app, "Ignoring *.log in the opened folder");
    wait(&mut app, "1 change");
    assert_eq!(fixture.svn(&["status"]), " M      .\r\n");

    menu(&mut app, "id:menu-ignored");
    wait(&mut app, "*.log in the opened folder  ·  hides 2 items");
    app.press("label:Stop ignoring a.log").unwrap();
    wait(&mut app, "No longer ignoring *.log in the opened folder");
    wait(&mut app, "2 changes");
    // Back to ignoring, and back to the start.
    app.press("id:undo").unwrap();
    wait(&mut app, "1 change");
    app.press_key("mod+z").unwrap();
    wait(&mut app, "2 changes");
    assert_eq!(fixture.svn(&["proplist", "."]), "");
}

#[test]
fn a_versioned_file_says_why_it_cannot_be_ignored() {
    let fixture = changed();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:more-of-this");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-versioned");
    app.press("id:menu-versioned").unwrap();
    wait(&mut app, "id:versioned-why");
    app.press("id:sheet-cancel").unwrap();
    gone(&mut app, "id:versioned-why");
}

#[test]
fn a_file_is_locked_after_signing_in_and_a_commit_can_keep_it() {
    let fixture = changed();
    let _server = fixture.protect("read");
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:more-of-this");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-lock");
    app.press("id:menu-lock").unwrap();
    wait(&mut app, "id:lock-message");
    app.type_text("id:lock-message", "Drawing").unwrap();
    app.press("id:sheet-lock").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Locked a.txt");
    wait(&mut app, "label:a.txt, Modified, locked");
    let held = |fixture: &Fixture| {
        let status = client().look(&fixture.wc, &Cancel::default()).unwrap();
        let held = status.held.into_iter();
        held.map(|h| (h.path, h.lock.comment)).collect::<Vec<_>>()
    };
    let expected = [("a.txt".to_owned(), "Drawing".to_owned())];
    assert_eq!(held(&fixture), expected);

    app.press("label:Commit a.txt").unwrap();
    wait(&mut app, "id:keep-locks");
    app.press("id:keep-locks").unwrap();
    app.type_text("id:message", "m").unwrap();
    app.press("id:commit").unwrap();
    wait(&mut app, "id:committed");
    assert_eq!(held(&fixture), expected);

    menu(&mut app, "id:menu-locks");
    wait(&mut app, "id:locks-list");
    app.wait_until("my lock", Duration::from_secs(10), |s| {
        let texts = s.texts();
        texts
            .iter()
            .any(|text| text.starts_with("You have locked it"))
    })
    .unwrap();
}

/// Another working copy, on `server` too.
fn other(fixture: &Fixture, server: &Server) -> PathBuf {
    let other = fixture.other();
    let url = format!("svn://127.0.0.1:{}", server.port);
    let place = other.display().to_string();
    fixture.svn(&["relocate", &url, &place]);
    other
}

/// Someone else has locked `a.txt`.
fn theirs(fixture: &Fixture, server: &Server) -> PathBuf {
    let other = other(fixture, server);
    let done = client_of(CAI)
        .lock(&other, &["a.txt".to_owned()], "For today")
        .unwrap();
    assert_eq!(done.done, ["a.txt"]);
    other
}

#[test]
fn taking_over_names_the_owner_and_asks_first() {
    let fixture = changed();
    let server = fixture.protect("read");
    let other = theirs(&fixture, &server);
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:more-of-this");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "Nothing new on the server");
    app.press("id:tab-changes").unwrap();
    wait(&mut app, "label:a.txt, Modified, cai has it");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-take-over");
    app.press("id:menu-take-over").unwrap();
    wait(&mut app, "Take over the lock of cai?");
    // Cancel is what Enter presses.
    app.press_key("enter").unwrap();
    gone(&mut app, "id:prompt");
    let holder = || client_of(CAI).incoming(&other, &Cancel::default()).unwrap();
    assert_eq!(holder().locks[0].lock.owner, "cai");

    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-take-over");
    app.press("id:menu-take-over").unwrap();
    wait(&mut app, "id:sheet-force");
    app.press("id:sheet-force").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Took over a.txt");
    wait(&mut app, "label:a.txt, Modified, locked");
    assert_eq!(holder().locks[0].lock.owner, "ana");
}

#[test]
fn a_refused_lock_names_who_has_it() {
    let fixture = changed();
    let server = fixture.protect("read");
    theirs(&fixture, &server);
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:more-of-this");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-lock");
    app.press("id:menu-lock").unwrap();
    wait(&mut app, "id:sheet-lock");
    app.press("id:sheet-lock").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Locked nothing");
    let texts = app.screen().texts();
    let named = |text: &&str| text.starts_with("a.txt: cai has locked it, since");
    assert!(texts.iter().any(named), "{texts:?}");
}

#[test]
fn who_may_not_lock_can_sign_in_as_someone_else() {
    let fixture = changed();
    let _server = fixture.protect("read");
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:more-of-this");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-lock");
    app.press("id:menu-lock").unwrap();
    wait(&mut app, "id:sheet-lock");
    app.press("id:sheet-lock").unwrap();
    sign_in(&mut app, BEN);
    wait(&mut app, "Nothing was locked");
    wait(&mut app, "Sign in as someone else");
    app.press("Sign in as someone else").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Locked a.txt");
}

#[test]
fn an_update_tells_that_a_lock_is_gone() {
    let fixture = changed();
    fixture.add_elsewhere("new.txt", "new\n");
    let server = fixture.protect("read");
    let ana = client_of(ANA);
    ana.lock(&fixture.wc, &["a.txt".to_owned()], "").unwrap();
    let other = other(&fixture, &server);
    let cai = client_of(CAI);
    let never = Cancel::default();
    let shown = cai.incoming(&other, &never).unwrap().locks;
    cai.take_over(&other, &shown, "").unwrap();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "label:a.txt, Modified, locked");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "cai took over your lock on a.txt.");
    app.wait_until("an answer", Duration::from_secs(20), |s| {
        s.enabled("id:update").unwrap_or(false)
    })
    .unwrap();
    app.press("id:update").unwrap();
    wait(&mut app, "id:updated");
    wait(&mut app, "id:lost-locks");
    assert_eq!(fixture.read("a.txt"), "new a\n");
}

#[test]
fn a_narrow_window_keeps_the_name_and_the_log() {
    let fixture = changed();
    let (mut app, _support) = start(&fixture);
    wait(&mut app, "id:log-of-this");
    app.set_viewport(size(px(720.0), px(420.0))).unwrap();
    gone(&mut app, "id:log-of-this");
    let name = app.screen().layout("id:diff-path").unwrap().unwrap();
    assert!(name.bounds.size.width >= px(60.0), "{name:?}");
    app.press("id:more-of-this").unwrap();
    wait(&mut app, "id:menu-log");
    app.press("id:menu-log").unwrap();
    wait(&mut app, "all");
}
