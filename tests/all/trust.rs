//! Certificates that can't be verified: what is asked, and what is trusted after it. Every
//! server is on this computer, with a certificate made for the test.

use std::{
    fs,
    sync::{Arc, Mutex},
};

use crate::common::{ANA, Fixture, svn_program, web::MESSAGE, web::SecureWeb};
use ultra_svn::svn::{
    Ask, Before, Cancel,
    CertificateProblem::{self, *},
    CertificateQuestion, LogSource, Question, Reply, Secret, SvnBackend, SvnCli, UpdateError,
    UpdateProblem,
};

const UUID: &str = "0d2ff0d6-0000-4000-8000-000000000002";

#[derive(Clone, Copy)]
enum Answer {
    No,
    Once,
    Always,
    /// The server shows this certificate from now on, and the user trusts what was shown.
    OnceButThen(&'static str),
}

struct User {
    answers: Mutex<Vec<Answer>>,
    asked: Mutex<Vec<CertificateQuestion>>,
    web: Arc<SecureWeb>,
}

impl Ask for User {
    fn ask(&self, question: Question, _: &Cancel) -> Reply {
        match question {
            Question::SignIn(_) => Reply::SignIn {
                user: ANA.0.to_owned(),
                password: Secret::new(ANA.1.to_owned()),
                remember: false,
            },
            Question::Certificate(question) => {
                self.asked.lock().unwrap().push(question);
                match self.answers.lock().unwrap().remove(0) {
                    Answer::No => Reply::Cancel,
                    Answer::Once => Reply::Trust { always: false },
                    Answer::Always => Reply::Trust { always: true },
                    Answer::OnceButThen(other) => {
                        self.web.show(other);
                        Reply::Trust { always: false }
                    }
                }
            }
        }
    }
}

struct Lab {
    fixture: Fixture,
    web: Arc<SecureWeb>,
}

impl Lab {
    fn new(certificate: &str, wants_sign_in: bool) -> Lab {
        Lab {
            fixture: Fixture::empty(),
            web: Arc::new(SecureWeb::start(UUID, wants_sign_in, certificate)),
        }
    }

    fn client(&self, answers: &[Answer]) -> (SvnCli, Arc<User>) {
        let user = Arc::new(User {
            answers: Mutex::new(answers.to_vec()),
            asked: Mutex::default(),
            web: self.web.clone(),
        });
        let svn = SvnCli::at(svn_program()).unwrap();
        let settings = Some(self.fixture.settings());
        (svn.with(settings, Some(user.clone())), user)
    }

    fn log(&self, svn: &SvnCli) -> Result<String, UpdateError> {
        let source = LogSource {
            root: self.web.url(),
            path: String::new(),
            peg: 1,
            folder: true,
        };
        let mut message = String::new();
        svn.log(&source, None, 9, &Cancel::default(), &mut |r| {
            message = r.message;
        })?;
        Ok(message)
    }

    /// How many certificates the user's settings trust.
    fn trusted(&self) -> usize {
        let folder = self.fixture.settings().join("auth").join("svn.ssl.server");
        fs::read_dir(folder).map_or(0, |entries| entries.count())
    }

    /// Private folders beside the settings.
    fn private(&self) -> usize {
        let beside = self.fixture.settings().with_file_name("app.ultra.svn");
        fs::read_dir(beside).map_or(0, |entries| entries.count())
    }
}

fn asked(user: &User) -> Vec<(Vec<CertificateProblem>, Before)> {
    let asked = std::mem::take(&mut *user.asked.lock().unwrap());
    assert!(user.answers.lock().unwrap().is_empty(), "asked too little");
    asked.into_iter().map(|q| (q.problems, q.before)).collect()
}

fn ok() -> Result<String, UpdateError> {
    Ok(MESSAGE.to_owned())
}

#[test]
fn trusted_once_it_lasts_as_long_as_the_client() {
    let lab = Lab::new("first", true);
    let (svn, user) = lab.client(&[Answer::No, Answer::Once]);
    let error = lab.log(&svn).unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Certificate);
    // Nobody was there before the user said yes.
    assert_eq!((lab.trusted(), lab.private()), (0, 0));

    // The sign-in comes after it, and both are asked for once.
    assert_eq!(lab.log(&svn), ok());
    assert_eq!(lab.log(&svn), ok());
    {
        let asked = user.asked.lock().unwrap();
        let (server, found) = (&asked[0].server, &asked[0].certificate);
        assert_eq!(*server, lab.web.realm());
        assert!(found.subject.contains("CN=localhost"), "{found:?}");
        assert!(found.issuer.contains("O=Ultra SVN test"));
        assert_eq!(found.hosts, ["localhost"]);
        assert_eq!((found.sha1.len(), found.sha256.len()), (40, 64));
        assert!(found.from < found.until && found.until.ends_with('Z'));
    }
    let nothing = (vec![UnknownIssuer], Before::Nothing);
    assert_eq!(asked(&user), [nothing.clone(), nothing.clone()]);
    assert_eq!((lab.trusted(), lab.private()), (0, 1));
    drop((svn, user));
    assert_eq!(lab.private(), 0);

    let (svn, user) = lab.client(&[Answer::No]);
    assert!(lab.log(&svn).is_err());
    assert_eq!(asked(&user), [nothing]);
}

#[test]
fn always_trusted_it_is_saved_for_every_client() {
    let lab = Lab::new("first", false);
    let (svn, user) = lab.client(&[Answer::Always]);
    assert_eq!(lab.log(&svn), ok());
    assert_eq!((asked(&user).len(), lab.trusted()), (1, 1));
    let (svn, user) = lab.client(&[]);
    assert_eq!(lab.log(&svn), ok());
    // `svn` by itself reads it too.
    let mut command = std::process::Command::new(svn_program());
    command.args(["log", &lab.web.url(), "--non-interactive", "--config-dir"]);
    let output = command.arg(lab.fixture.settings()).output().unwrap();
    assert!(String::from_utf8_lossy(&output.stdout).contains(MESSAGE));

    // Another certificate, also one that only the date tells apart, is asked about.
    lab.web.show("second");
    let (svn, second) = lab.client(&[Answer::No, Answer::Once]);
    assert!(lab.log(&svn).is_err());
    assert_eq!(lab.log(&svn), ok());
    let changed = (vec![UnknownIssuer], Before::Another);
    assert_eq!(asked(&second), [changed.clone(), changed]);
    assert_eq!(asked(&user), []);
}

#[test]
fn only_the_problems_that_were_shown_are_accepted() {
    // With the number that Subversion saves for them.
    for (certificate, expected, more) in [
        ("expired", vec![Expired, UnknownIssuer], "V 2\n10\n"),
        ("future", vec![NotYetValid, UnknownIssuer], "V 1\n9\n"),
        ("host", vec![OtherHost, UnknownIssuer], "V 2\n12\n"),
    ] {
        let lab = Lab::new(certificate, false);
        let (svn, user) = lab.client(&[Answer::Always]);
        assert_eq!(lab.log(&svn), ok());
        let (mut problems, before) = asked(&user).remove(0);
        problems.sort_by_key(|p| format!("{p:?}"));
        let mut expected = expected;
        expected.sort_by_key(|p| format!("{p:?}"));
        assert_eq!((problems, before), (expected, Before::Nothing));

        // As if it had been trusted before it had the first of them.
        let folder = lab.fixture.settings().join("auth").join("svn.ssl.server");
        let entry = fs::read_dir(folder).unwrap().next().unwrap().unwrap();
        let text = fs::read_to_string(entry.path()).unwrap();
        let fewer = text.replace(more, "V 1\n8\n");
        assert_ne!(fewer, text);
        fs::write(entry.path(), fewer).unwrap();
        let (svn, user) = lab.client(&[Answer::No]);
        assert!(lab.log(&svn).is_err());
        assert_eq!(asked(&user)[0].1, Before::FewerProblems);
    }
}

#[test]
fn another_certificate_after_the_answer_is_asked_about_again() {
    let lab = Lab::new("first", false);
    let (svn, user) = lab.client(&[Answer::OnceButThen("second"), Answer::No]);
    let error = lab.log(&svn).unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Certificate);
    assert_eq!(
        lab.web
            .web
            .answered
            .load(std::sync::atomic::Ordering::Relaxed),
        2
    );
    let kinds: Vec<_> = asked(&user).into_iter().map(|(_, before)| before).collect();
    assert_eq!(kinds, [Before::Nothing, Before::Another]);
}

#[test]
fn settings_that_save_nothing_are_respected() {
    let lab = Lab::new("first", false);
    let settings = lab.fixture.settings();
    fs::create_dir_all(&settings).unwrap();
    fs::write(
        settings.join("servers"),
        "[global]\nstore-auth-creds = no\n",
    )
    .unwrap();
    let (svn, user) = lab.client(&[Answer::Always, Answer::Once]);
    // It isn't offered, and it wouldn't be done.
    assert!(lab.log(&svn).is_err());
    assert_eq!(lab.log(&svn), ok());
    let offered = user.asked.lock().unwrap()[0].clone();
    assert!(!offered.can_trust_always && offered.can_trust_once);
    assert_eq!(lab.trusted(), 0);
}
