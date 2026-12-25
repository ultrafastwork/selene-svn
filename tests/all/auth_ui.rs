//! Signing in and trusting a server in the real UI, headless, with real servers.

use std::{fs, path::Path, time::Duration};

use crate::common::{
    ANA, BEN, Fixture,
    web::{MESSAGE, SecureWeb},
};
use nsh_core::{
    geometry::{px, size},
    platform::Os,
};
use nsh_engine::EngineConfig;
use nsh_testing::Headless;

fn start(fixture: &Fixture) -> Headless {
    let mut config = EngineConfig::new(ultra_svn::root(Some(fixture.settings())));
    config.environment.os = Os::Windows;
    config.viewport = size(px(1200.0), px(780.0));
    let mut app = Headless::start(config).unwrap();
    app.on_open_dialog(vec![fixture.wc.clone()]).unwrap();
    app.press("Open folder").unwrap();
    app
}

fn wait(app: &mut Headless, selector: &str) {
    app.wait_for_within(selector, Duration::from_secs(20))
        .unwrap();
}

fn gone(app: &mut Headless, selector: &str) {
    app.wait_for_gone(selector, Duration::from_secs(10))
        .unwrap();
}

fn enabled(app: &Headless, selector: &str) -> bool {
    app.screen().enabled(selector).unwrap()
}

fn sign_in(app: &mut Headless, (user, password): (&str, &str)) {
    wait(app, "id:sign-in-user");
    app.clear("id:sign-in-user").unwrap();
    app.type_text("id:sign-in-user", user).unwrap();
    app.type_text("id:sign-in-password", password).unwrap();
    app.press("id:sign-in").unwrap();
}

/// A repository with a new file from someone else, and two that changed here.
fn fixture() -> Fixture {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a\n");
    fixture.write("b.txt", "b\n");
    fixture.commit_all();
    fixture.add_elsewhere("theirs.txt", "theirs\n");
    fixture.write("a.txt", "new a\n");
    fixture.write("b.txt", "new b\n");
    fixture
}

const WRONG: &str = "The server didn't accept this user name and password. Try again.";

#[test]
fn a_commit_goes_on_with_its_message_and_ticks() {
    let fixture = fixture();
    let _server = fixture.protect("read");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("label:Commit b.txt").unwrap();
    app.press("label:b.txt, Modified").unwrap();
    app.type_text("id:message", "My words").unwrap();
    app.press("id:commit").unwrap();
    wait(&mut app, "Sign in");
    app.wait_for("Realm: Test realm").unwrap();
    app.wait_for("You stay signed in until Ultra SVN closes.")
        .unwrap();
    assert!(!enabled(&app, "id:sign-in"));

    // Cancelled, everything is as it was, and nobody asks by themselves.
    app.press("id:prompt-cancel").unwrap();
    wait(&mut app, "id:commit-error");
    gone(&mut app, "id:prompt");
    wait(&mut app, "Commit 1 change");
    let message = |app: &Headless| {
        let text = app.screen().input_text("id:message").unwrap();
        text.map(str::to_owned)
    };
    assert_eq!(message(&app).as_deref(), Some("My words"));
    assert!(app.shows("1 selected"));
    assert!(!app.shows("id:prompt"));

    app.press("id:commit").unwrap();
    sign_in(&mut app, (ANA.0, "wrong"));
    wait(&mut app, WRONG);
    // The name is there already, and Enter is enough.
    assert_eq!(
        app.screen().input_text("id:sign-in-user").unwrap(),
        Some(ANA.0)
    );
    assert_eq!(message(&app).as_deref(), Some("My words"));
    app.type_text("id:sign-in-password", ANA.1).unwrap();
    app.press_key("enter").unwrap();
    wait(&mut app, "Committed revision 3");
    gone(&mut app, "id:prompt");
    assert_eq!(fixture.message(), "My words");
    assert_eq!(fixture.changed(), ["M /b.txt"]);
    wait(&mut app, "1 change");
}

#[test]
fn escape_cancels_and_try_again_asks_again() {
    let fixture = fixture();
    let _server = fixture.protect("none");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "id:prompt");
    app.press_key("escape").unwrap();
    wait(&mut app, "id:incoming-error");
    gone(&mut app, "id:prompt");

    app.press("Try again").unwrap();
    wait(&mut app, "id:prompt");
    app.press("id:remember").unwrap();
    app.wait_for(
        "Subversion saves the password, encrypted by Windows. Other Subversion programs use it too.",
    )
    .unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "1 incoming change up to r2");
    app.press("id:tab-log").unwrap();
    wait(&mut app, "2 revisions");
    drop(app);

    // It was remembered.
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "1 incoming change up to r2");
    app.press("id:update").unwrap();
    wait(&mut app, "Updated to revision 2");
}

#[test]
fn one_answer_is_for_everything_that_waits() {
    let fixture = fixture();
    let _server = fixture.protect("none");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "id:prompt");
    app.press("id:prompt-cancel").unwrap();
    wait(&mut app, "id:incoming-error");
    app.press("id:tab-log").unwrap();
    wait(&mut app, "id:prompt");
    app.press("id:prompt-cancel").unwrap();
    wait(&mut app, "id:log-error");
    // Both at once.
    app.press("Refresh").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "2 revisions");
    gone(&mut app, "id:prompt");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "1 incoming change up to r2");
    assert!(!app.shows("id:prompt"));
}

#[test]
fn someone_who_may_not_can_be_someone_else() {
    let fixture = fixture();
    let _server = fixture.protect("none");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("label:Commit a.txt").unwrap();
    app.type_text("id:message", "Mine").unwrap();
    app.press("id:commit").unwrap();
    sign_in(&mut app, BEN);
    wait(
        &mut app,
        "You are not allowed to commit here. Ask whoever runs the server for access, or sign in as someone else.",
    );
    app.press("id:other-sign-in").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Committed revision 3");
    assert_eq!(fixture.message(), "Mine");
}

#[test]
fn choices_that_are_not_written_yet_stay() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "old\n");
    fixture.commit_all();
    fixture.commit_elsewhere("a.txt", "theirs\n");
    fixture.write("a.txt", "mine\n");
    fixture.svn(&["update", "--accept", "postpone"]);
    let _server = fixture.protect("none");
    let mut app = start(&fixture);
    wait(&mut app, "1 conflict left to decide");
    app.press("id:theirs-1").unwrap();
    app.wait_for("Everything is decided").unwrap();
    app.press("id:tab-incoming").unwrap();
    sign_in(&mut app, ANA);
    wait(&mut app, "Up to date at r2");
    app.press("id:tab-changes").unwrap();
    wait(&mut app, "Everything is decided");
}

#[test]
fn closing_does_not_wait_for_an_answer() {
    let fixture = fixture();
    let _server = fixture.protect("none");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-incoming").unwrap();
    wait(&mut app, "id:prompt");
    let start = std::time::Instant::now();
    drop(app);
    assert!(start.elapsed() < Duration::from_secs(5));
}

/// Lets the working copy use `web`.
fn secure(fixture: &Fixture, certificate: &str) -> SecureWeb {
    let uuid = fixture.svn(&["info", "--show-item", "repos-uuid", "--no-newline"]);
    let web = SecureWeb::start(&uuid, false, certificate);
    let problems = "--trust-server-cert-failures=unknown-ca,cn-mismatch,expired";
    fixture.svn(&["relocate", problems, &web.url()]);
    web
}

fn saved(settings: &Path) -> usize {
    let folder = settings.join("auth").join("svn.ssl.server");
    fs::read_dir(folder).map_or(0, |entries| entries.count())
}

#[test]
fn a_certificate_is_shown_before_it_is_trusted() {
    let fixture = fixture();
    let web = secure(&fixture, "first");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-log").unwrap();
    wait(&mut app, "Do you trust this server?");
    let really = format!(
        "Ultra SVN can't verify that this is really https://localhost:{}.",
        web.port
    );
    app.wait_for(&really).unwrap();
    app.wait_for("Subversion doesn't know who issued it. Anyone can make a certificate like this.")
        .unwrap();
    app.wait_for("CN=localhost, O=Ultra SVN test").unwrap();
    // Enter alone trusts nobody.
    app.press_key("enter").unwrap();
    wait(&mut app, "id:log-error");
    gone(&mut app, "id:prompt");

    app.press("Try again").unwrap();
    wait(&mut app, "id:prompt");
    app.press("id:trust-once").unwrap();
    wait(&mut app, MESSAGE);
    // What was trusted once is only that.
    assert_eq!(saved(&fixture.settings()), 0);
    drop(app);

    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-log").unwrap();
    wait(&mut app, "id:prompt");
    app.press("id:trust-always").unwrap();
    wait(&mut app, MESSAGE);
    assert_eq!(saved(&fixture.settings()), 1);
    drop(app);

    web.show("second");
    let mut app = start(&fixture);
    wait(&mut app, "2 changes");
    app.press("id:tab-log").unwrap();
    wait(&mut app, "The server's certificate changed");
    app.wait_for("This is not the certificate you trusted for this server before. Someone may be pretending to be the server. Ask whoever runs it whether the certificate was replaced, and compare the fingerprint, before you trust it.")
        .unwrap();
    app.press("id:prompt-cancel").unwrap();
    wait(&mut app, "id:log-error");
}
