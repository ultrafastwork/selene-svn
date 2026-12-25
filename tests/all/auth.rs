//! Signing in with the real `svn`, on servers of this computer and with settings of the
//! tests' own.

use std::{
    fs,
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::Duration,
};

use crate::common::{ANA, BEN, Fixture, svn_program, web::Web};
use ultra_svn::svn::{
    Ask, Cancel, Change, CommitError, CommitProblem, Committed, LogPart, LogSource, Question,
    Reply, Secret, SignInQuestion, SvnBackend, SvnCli, UpdateError, UpdateProblem, Why,
};

type Answer = Box<dyn FnMut(&SignInQuestion) -> Reply + Send>;

/// Answers in the place of the user, and keeps the questions.
#[derive(Default)]
struct User {
    answers: Mutex<Vec<Answer>>,
    asked: Mutex<Vec<SignInQuestion>>,
}

impl Ask for User {
    fn ask(&self, question: Question, _: &Cancel) -> Reply {
        let Question::SignIn(question) = question else {
            panic!("{question:?}");
        };
        let mut answers = self.answers.lock().unwrap();
        assert!(!answers.is_empty(), "asked once more: {question:?}");
        let reply = answers.remove(0)(&question);
        self.asked.lock().unwrap().push(question);
        reply
    }
}

impl User {
    fn will(&self, mut answer: impl FnMut() -> Reply + Send + 'static) {
        let answer = Box::new(move |_: &SignInQuestion| answer());
        self.answers.lock().unwrap().push(answer);
    }

    fn will_sign_in(&self, (user, password): (&'static str, &'static str), remember: bool) {
        self.will(move || Reply::SignIn {
            user: user.to_owned(),
            password: Secret::new(password.to_owned()),
            remember,
        });
    }

    /// Why it was asked, and with which name filled in, since the last time.
    fn asked(&self) -> Vec<(Why, String)> {
        let asked = std::mem::take(&mut *self.asked.lock().unwrap());
        assert!(self.answers.lock().unwrap().is_empty(), "asked too little");
        asked.into_iter().map(|q| (q.why, q.user)).collect()
    }
}

fn client(fixture: &Fixture) -> (SvnCli, Arc<User>) {
    client_at(&svn_program(), fixture)
}

fn client_at(program: &Path, fixture: &Fixture) -> (SvnCli, Arc<User>) {
    let user = Arc::new(User::default());
    let svn = SvnCli::at(program.to_path_buf()).unwrap();
    (svn.with(Some(fixture.settings()), Some(user.clone())), user)
}

/// How many new things the server has.
fn incoming(svn: &SvnCli, fixture: &Fixture) -> Result<usize, UpdateError> {
    let found = svn.incoming(&fixture.wc, &Cancel::default())?;
    Ok(found.items.len())
}

fn changes(svn: &SvnCli, fixture: &Fixture) -> Vec<Change> {
    svn.status(&fixture.wc, &Cancel::default()).unwrap()
}

fn commit(svn: &SvnCli, fixture: &Fixture) -> Result<Committed, CommitError> {
    let changes = changes(svn, fixture);
    svn.commit(&fixture.wc, &changes, "First\n\nmore", false, &|_| {})
}

/// The sign-ins in the settings of the test, as `svn` wrote them.
fn saved(fixture: &Fixture) -> Vec<String> {
    let folder = fixture.settings().join("auth").join("svn.simple");
    let entries = fs::read_dir(folder).into_iter().flatten();
    entries
        .map(|e| String::from_utf8_lossy(&fs::read(e.unwrap().path()).unwrap()).into_owned())
        .collect()
}

/// Every file under `folder` that holds `words`.
fn holding(folder: &Path, words: &str) -> Vec<String> {
    let mut found = Vec::new();
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            found.extend(holding(&path, words));
        } else if let Ok(bytes) = fs::read(&path)
            && bytes.windows(words.len()).any(|w| w == words.as_bytes())
        {
            found.push(path.display().to_string());
        }
    }
    found
}

fn needed(user: &str) -> (Why, String) {
    (Why::Needed, user.to_owned())
}

#[test]
fn a_sign_in_lasts_as_long_as_the_client() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    fixture.add_elsewhere("new.txt", "new");
    let (svn, user) = client(&fixture);
    user.will_sign_in(ANA, false);
    assert_eq!(incoming(&svn, &fixture), Ok(1));
    let question = user.asked.lock().unwrap()[0].clone();
    assert_eq!(question.realm.as_deref(), Some("Test realm"));
    assert!(question.server.starts_with("svn://127.0.0.1:") && question.can_remember);
    assert_eq!(user.asked(), [needed("")]);

    // Everything else of the same repository goes with it, whether by folder or by URL.
    let cancel = Cancel::default();
    let source = svn.log_source(&fixture.wc, ".", &cancel).unwrap().unwrap();
    let mut messages = Vec::new();
    svn.log(&source, None, 9, &cancel, &mut |r| messages.push(r.message))
        .unwrap();
    assert_eq!(messages, ["other"]);
    let found = svn.incoming(&fixture.wc, &cancel).unwrap();
    let diff = svn.incoming_diff(&fixture.wc, &found.items[0], found.revision, &cancel);
    assert!(diff.is_ok());
    svn.update(&fixture.wc, ".", &found, &cancel, &|_| {})
        .unwrap();
    assert_eq!(fixture.read("new.txt"), "new");
    assert_eq!(user.asked(), []);
    assert_eq!(saved(&fixture), [] as [String; 0]);

    let (svn, user) = client(&fixture);
    user.will(|| Reply::Cancel);
    let error = incoming(&svn, &fixture).unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Authentication);
    assert_eq!(user.asked(), [needed("")]);
}

#[test]
fn a_wrong_password_is_asked_for_again() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    let (svn, user) = client(&fixture);
    user.will_sign_in(("nobody", "x"), true);
    user.will_sign_in((ANA.0, "wrong"), true);
    user.will_sign_in(ANA, false);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    let wrong = |user: &str| (Why::Wrong, user.to_owned());
    assert_eq!(user.asked(), [needed(""), wrong("nobody"), wrong("ana")]);
    assert_eq!(saved(&fixture), [] as [String; 0]);
}

#[test]
fn remembered_it_is_saved_by_subversion_and_encrypted() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    let (svn, user) = client(&fixture);
    user.will_sign_in(ANA, true);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert_eq!(user.asked(), [needed("")]);
    let entries = saved(&fixture);
    assert!(entries.len() == 1 && entries[0].contains("wincrypt"));
    assert_eq!(holding(&fixture.settings(), ANA.1), [] as [String; 0]);

    // Subversion has it, so nobody is asked: not by this one, nor by the next.
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    let (svn, user) = client(&fixture);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert_eq!(user.asked(), []);

    // The password was changed on the server.
    let passwd = fixture.repository().join("conf").join("passwd");
    fs::write(passwd, "[users]\nana = newer\n").unwrap();
    user.will_sign_in(("ana", "newer"), true);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert_eq!(user.asked(), [(Why::SavedWrong, "ana".to_owned())]);
    let (svn, user) = client(&fixture);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert_eq!(user.asked(), []);
}

#[test]
fn a_name_that_was_saved_alone_gets_its_password() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    let settings = fixture.settings();
    fs::create_dir_all(&settings).unwrap();
    fs::write(settings.join("servers"), "[global]\nstore-passwords = no\n").unwrap();
    let (svn, user) = client(&fixture);
    // Even if somebody asks for it, the user's settings count.
    user.will_sign_in(ANA, true);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert!(!user.asked.lock().unwrap()[0].can_remember);
    assert!(saved(&fixture).iter().all(|e| !e.contains("password")));

    // What another program saves with these settings: only the name.
    let url = fixture.svn(&["info", "--show-item", "repos-root-url", "--no-newline"]);
    let mut command = std::process::Command::new(svn_program());
    command.args(["info", &url, "--non-interactive"]);
    command.args(["--username", ANA.0, "--password", ANA.1, "--config-dir"]);
    assert!(command.arg(&settings).output().unwrap().status.success());
    assert_eq!(saved(&fixture).len(), 1);

    fs::write(settings.join("servers"), "[global]\n").unwrap();
    // A wrong one leaves it as it was.
    let (svn, user) = client(&fixture);
    user.will_sign_in((ANA.0, "wrong"), true);
    user.will(|| Reply::Cancel);
    assert!(incoming(&svn, &fixture).is_err());
    assert_eq!(user.asked()[0], needed("ana"));
    assert!(saved(&fixture).len() == 1 && !saved(&fixture)[0].contains("password"));

    user.will_sign_in(ANA, true);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    assert_eq!(user.asked(), [needed("ana")]);
    assert!(saved(&fixture)[0].contains("wincrypt"));
}

#[test]
fn no_permission_is_not_a_wrong_password() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    fixture.write("a.txt", "a");
    let (svn, user) = client(&fixture);
    user.will_sign_in(BEN, false);
    let error = commit(&svn, &fixture).unwrap_err();
    assert_eq!(error.problem, CommitProblem::Forbidden, "{error}");
    assert_eq!(user.asked(), [needed("")]);

    // Somebody else may, and a wrong password on the way loses nothing.
    let other = || svn.sign_in(&fixture.wc, &Cancel::default());
    user.will_sign_in((ANA.0, "wrong"), false);
    assert_eq!(other(), Ok(true));
    user.will(|| Reply::Cancel);
    let error = commit(&svn, &fixture).unwrap_err();
    assert_eq!(error.problem, CommitProblem::Authentication);
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    user.will_sign_in(ANA, false);
    assert_eq!(other(), Ok(true));
    assert_eq!(commit(&svn, &fixture).unwrap().revision, Some(1));
    let why: Vec<_> = user.asked().into_iter().map(|(why, _)| why).collect();
    assert_eq!(why, [Why::Other, Why::Wrong, Why::Other]);
}

#[test]
fn a_commit_goes_on_after_the_sign_in() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("read");
    fs::create_dir(fixture.wc.join("new")).unwrap();
    fixture.write("new/a.txt", "a");
    let (svn, user) = client(&fixture);
    // Reading needs none.
    assert_eq!(incoming(&svn, &fixture), Ok(0));
    user.will_sign_in((ANA.0, "wrong"), false);
    user.will_sign_in(ANA, true);
    assert_eq!(commit(&svn, &fixture).unwrap().revision, Some(1));
    assert_eq!(user.asked().len(), 2);
    assert_eq!(fixture.message(), "First\n\nmore");
    assert_eq!(fixture.changed(), ["A /new", "A /new/a.txt"]);
    assert_eq!(fixture.youngest(), 1);
}

#[test]
fn a_commit_does_not_go_on_with_something_else() {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a");
    fixture.write("b.txt", "b");
    fixture.commit_all();
    let _server = fixture.protect("read");
    fixture.write("a.txt", "new");
    fixture.write("b.txt", "new");
    let (svn, user) = client(&fixture);
    let gone = fixture.wc.join("a.txt");
    user.will(move || {
        // While the question shows. It would be deleted for everybody.
        fs::remove_file(&gone).unwrap();
        Reply::SignIn {
            user: ANA.0.to_owned(),
            password: Secret::new(ANA.1.to_owned()),
            remember: false,
        }
    });
    let error = commit(&svn, &fixture).unwrap_err();
    assert_eq!(error.problem, CommitProblem::Changed, "{error}");
    assert_eq!(fixture.youngest(), 1);
}

#[test]
fn a_declined_update_can_be_started_again() {
    let fixture = Fixture::empty();
    let server = fixture.protect("read");
    fixture.add_elsewhere("new.txt", "new");
    let (svn, user) = client(&fixture);
    let cancel = Cancel::default();
    let found = svn.incoming(&fixture.wc, &cancel).unwrap();
    // From now on it wants to know who asks.
    let conf = fixture.repository().join("conf").join("svnserve.conf");
    let text = fs::read_to_string(&conf).unwrap();
    fs::write(
        &conf,
        text.replace("anon-access = read", "anon-access = none"),
    )
    .unwrap();
    let update = || svn.update(&fixture.wc, ".", &found, &cancel, &|_| {});
    user.will(|| Reply::Cancel);
    assert_eq!(update().unwrap_err().problem, UpdateProblem::Authentication);
    assert!(!fixture.wc.join("new.txt").exists());

    // Someone else's change while the question shows is not missed.
    let (other, url) = (fixture.settings(), fixture.wc.clone());
    user.will(move || {
        let mut command = std::process::Command::new(svn_program());
        command.args(["propset", "color", "blue", "."]);
        command.arg("--config-dir").arg(&other).current_dir(&url);
        assert!(command.output().unwrap().status.success());
        Reply::SignIn {
            user: ANA.0.to_owned(),
            password: Secret::new(ANA.1.to_owned()),
            remember: false,
        }
    });
    assert_eq!(update().unwrap_err().problem, UpdateProblem::Changed);
    let found = svn.incoming(&fixture.wc, &cancel).unwrap();
    svn.update(&fixture.wc, ".", &found, &cancel, &|_| {})
        .unwrap();
    assert_eq!(fixture.read("new.txt"), "new");
    assert_eq!(user.asked().len(), 2);
    drop(server);
}

#[test]
fn requests_at_the_same_time_ask_once() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    fixture.add_elsewhere("new.txt", "new");
    let (svn, user) = client(&fixture);
    let cancel = Cancel::default();
    let source = svn.log_source(&fixture.wc, ".", &cancel).unwrap().unwrap();
    let log = || svn.log(&source, None, 9, &cancel, &mut |_| {});
    let slowly = |reply: fn() -> Reply| {
        move || {
            // The others are refused in the meantime.
            thread::sleep(Duration::from_millis(500));
            reply()
        }
    };
    let both = || {
        thread::scope(|scope| {
            let first = scope.spawn(|| incoming(&svn, &fixture));
            let second = scope.spawn(log);
            (first.join().unwrap(), second.join().unwrap())
        })
    };
    user.will(slowly(|| Reply::Cancel));
    let (first, second) = both();
    assert!(first.is_err() && second.is_err());
    user.will(slowly(|| Reply::SignIn {
        user: ANA.0.to_owned(),
        password: Secret::new(ANA.1.to_owned()),
        remember: false,
    }));
    let done = LogPart::default();
    assert_eq!(both(), (Ok(1), Ok(done)));
    assert_eq!(user.asked().len(), 2);
}

#[test]
fn a_web_server_is_understood_too() {
    let fixture = Fixture::empty();
    let web = Web::start("0d2ff0d6-0000-4000-8000-000000000001", true);
    let source = LogSource {
        root: web.url(),
        path: String::new(),
        peg: 1,
        folder: true,
    };
    let (svn, user) = client(&fixture);
    let log = |svn: &SvnCli| {
        let mut messages = Vec::new();
        svn.log(&source, None, 9, &Cancel::default(), &mut |r| {
            messages.push(r.message);
        })
        .map(|_| messages)
    };
    user.will_sign_in((ANA.0, "wrong"), false);
    user.will_sign_in(BEN, false);
    assert_eq!(log(&svn).unwrap_err().problem, UpdateProblem::Forbidden);
    let realm = user.asked.lock().unwrap()[0].realm.clone();
    assert_eq!(realm.as_deref(), Some("Web realm"));
    let wrong = (Why::Wrong, ANA.0.to_owned());
    assert_eq!(user.asked(), [needed(""), wrong]);

    let (svn, user) = client(&fixture);
    user.will_sign_in(ANA, true);
    assert_eq!(log(&svn).unwrap(), [crate::common::web::MESSAGE]);
    assert_eq!(log(&svn).unwrap().len(), 1);
    assert_eq!(user.asked(), [needed("")]);
    assert!(saved(&fixture)[0].contains("wincrypt"));
}

/// `svn` with somebody who writes down what it was started with.
fn watched(fixture: &Fixture) -> std::path::PathBuf {
    let folder = fixture.settings().with_file_name("watched");
    fs::create_dir_all(&folder).unwrap();
    let program = folder.join("svn.cmd");
    let script = format!(
        "@echo off\r\n>>\"%~dp0seen.txt\" echo %*\r\n>>\"%~dp0seen.txt\" set\r\n\"{}\" %*\r\n",
        svn_program().display()
    );
    fs::write(&program, script).unwrap();
    program
}

#[test]
fn the_password_is_seen_nowhere() {
    let fixture = Fixture::empty();
    let _server = fixture.protect("none");
    let program = watched(&fixture);
    // Easy to find, however it is written.
    const TYPED: &str = "Typed-Wrongly-5150";
    let mut told = String::new();
    for remember in [false, true] {
        fixture.write(&format!("{remember}.txt"), "a");
        let (svn, user) = client_at(&program, &fixture);
        user.will_sign_in((ANA.0, TYPED), remember);
        user.will(|| Reply::Cancel);
        told += &format!("{:?}", incoming(&svn, &fixture));
        user.will_sign_in((ANA.0, TYPED), remember);
        user.will_sign_in(ANA, remember);
        let changes = changes(&svn, &fixture);
        let progress = |p| assert!(!format!("{p:?}").contains(ANA.1));
        told += &format!(
            "{:?}",
            svn.commit(&fixture.wc, &changes, "m", false, &progress)
        );
        assert_eq!(user.asked().len(), 4);
    }
    let seen = fs::read(program.with_file_name("seen.txt")).unwrap();
    let seen = String::from_utf8_lossy(&seen).into_owned();
    // It did look: the user name is an argument.
    assert!(seen.contains("--username ana") && seen.contains("--password-from-stdin"));
    // `ä` may be written in another way there.
    for word in [TYPED, "right p"] {
        assert!(!seen.contains(word) && !told.contains(word), "{told}");
        let everywhere = fixture.settings().parent().unwrap().to_path_buf();
        assert_eq!(holding(&everywhere, word), [] as [String; 0]);
    }
}
