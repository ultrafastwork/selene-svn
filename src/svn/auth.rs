//! Signing in, and trusting a server whose certificate can't be verified.
//!
//! `svn` runs without its interactive mode, so it only says that it was refused. Then
//! somebody asks the user, through [`Ask`], and the same command runs again.

use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use super::{
    Cancel, SvnError, names,
    probe::{self, Certificate, Server},
    secret::Secret,
    stamp::Stamp,
    store::{self, Once, Store, Trusted},
};

/// How often a request that waits for its turn looks whether it was cancelled.
const TICK: Duration = Duration::from_millis(100);

/// Asks the user. It blocks until there is an answer, or `cancel` is cancelled.
pub trait Ask: Send + Sync {
    fn ask(&self, question: Question, cancel: &Cancel) -> Reply;
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Question {
    SignIn(SignInQuestion),
    Certificate(CertificateQuestion),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SignInQuestion {
    /// Such as `https://svn.example.com`.
    pub server: String,
    /// What the server calls the place, if it says so.
    pub realm: Option<String>,
    /// The user name that is known, or nothing.
    pub user: String,
    pub why: Why,
    /// The last choice.
    pub remember: bool,
    /// Whether the user's Subversion settings let passwords be saved.
    pub can_remember: bool,
}

/// Why the user is asked for a sign-in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// There is none yet.
    Needed,
    /// The one just typed was not accepted.
    Wrong,
    /// The one Subversion has saved was not accepted.
    SavedWrong,
    /// `svn` can't take this user name.
    Name,
    /// The user wants another one.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertificateQuestion {
    pub server: String,
    pub certificate: Certificate,
    pub problems: Vec<CertificateProblem>,
    pub before: Before,
    pub can_trust_once: bool,
    pub can_trust_always: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CertificateProblem {
    NotYetValid,
    Expired,
    OtherHost,
    UnknownIssuer,
}

/// What the user trusted for this server until now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Before {
    Nothing,
    /// Another certificate.
    Another,
    /// This one, when it had fewer problems.
    FewerProblems,
}

#[derive(Debug)]
pub enum Reply {
    Cancel,
    SignIn {
        user: String,
        password: Secret,
        remember: bool,
    },
    Trust {
        always: bool,
    },
}

impl CertificateProblem {
    const ALL: [CertificateProblem; 4] = [
        CertificateProblem::NotYetValid,
        CertificateProblem::Expired,
        CertificateProblem::OtherHost,
        CertificateProblem::UnknownIssuer,
    ];

    /// Subversion's bit for it, and the words `svn` uses.
    fn known_as(self) -> (u32, &'static str) {
        match self {
            CertificateProblem::NotYetValid => (1, "certificate is not yet valid"),
            CertificateProblem::Expired => (2, "certificate has expired"),
            CertificateProblem::OtherHost => (4, "certificate issued for a different hostname"),
            CertificateProblem::UnknownIssuer => (8, "issuer is not trusted"),
        }
    }
}

/// What a server refused, from the words of `svn`.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Refusal {
    SignIn,
    /// `None` when there is a problem that is not known here.
    Certificate(Option<Vec<CertificateProblem>>),
}

impl Refusal {
    fn of(text: &str) -> Option<Refusal> {
        if is_certificate(text) {
            return Some(Refusal::Certificate(problems(text)));
        }
        needs_sign_in(text).then_some(Refusal::SignIn)
    }
}

pub(super) fn is_certificate(text: &str) -> bool {
    text.contains("E230001")
}

/// Whether the server wants another sign-in. That the user may not do something has the
/// same code, but another sign-in is not what is wrong then.
pub(super) fn needs_sign_in(text: &str) -> bool {
    text.contains("E215004")
        || (text.contains("E170001")
            && [
                "Can't get username or password",
                "Authentication error from server",
                "Authentication failed",
            ]
            .iter()
            .any(|words| text.contains(words)))
}

/// Whether the server knows the user, who may not do this.
pub(super) fn is_forbidden(text: &str) -> bool {
    ["E175013", "E170001", "E220004"]
        .iter()
        .any(|code| text.contains(code))
        && !needs_sign_in(text)
}

fn problems(text: &str) -> Option<Vec<CertificateProblem>> {
    let (_, words) = text.split_once("verification failed: ")?;
    let words = words.lines().next()?;
    words
        .split(", ")
        .map(|word| {
            let mut all = CertificateProblem::ALL.into_iter();
            all.find(|problem| problem.known_as().1 == word.trim())
        })
        .collect()
}

/// A sign-in that is not, or not yet, saved by Subversion.
struct SignIn {
    server: String,
    realm: Option<String>,
    user: String,
    password: Secret,
    /// Subversion should save it, and has not done so yet.
    remember: AtomicBool,
    /// The one it takes the place of, which comes back if the server doesn't accept it.
    before: Option<Arc<SignIn>>,
}

/// What one run of `svn` goes with.
#[derive(Clone, Default)]
pub(super) struct Access {
    /// How many questions were answered before.
    turn: u64,
    repository: Option<String>,
    sign_in: Option<Arc<SignIn>>,
    /// The settings folder, if it is not the one `svn` uses by itself.
    settings: Option<PathBuf>,
}

impl Access {
    /// The password is not among them.
    pub fn args(&self) -> Vec<OsString> {
        let mut args: Vec<OsString> = Vec::new();
        if let Some(settings) = &self.settings {
            let settings = names::readable(settings).unwrap_or_else(|| settings.clone());
            args.extend(["--config-dir".into(), settings.into()]);
        }
        if let Some(sign_in) = &self.sign_in {
            args.extend(["--username".into(), (&sign_in.user).into()]);
            args.push("--password-from-stdin".into());
            if sign_in.remember.load(Ordering::Acquire) {
                // Encrypted by Windows, or not at all.
                args.push("--config-option".into());
                args.push("servers:global:store-plaintext-passwords=no".into());
            } else {
                args.push("--no-auth-cache".into());
            }
        }
        args
    }

    pub fn set_repository(&mut self, repository: String) {
        self.repository = Some(repository);
    }

    pub fn password(&self) -> Option<&Secret> {
        self.sign_in.as_ref().map(|sign_in| &sign_in.password)
    }
}

#[derive(Default)]
struct State {
    /// Counts the answers.
    turn: u64,
    /// Somebody is asking right now.
    asking: bool,
    /// The last answer about a repository or a server, and whether it was yes.
    answers: HashMap<String, (u64, bool)>,
    /// By the URL of the repository.
    sign_ins: HashMap<String, Arc<SignIn>>,
    /// The repository of a folder, while its working copy is as it was.
    repositories: HashMap<PathBuf, (Option<Stamp>, String)>,
    /// The servers with a certificate in there.
    once: Option<(Once, Vec<String>)>,
    /// What [`Store::set_aside`] took away, by repository.
    aside: HashMap<String, (PathBuf, Vec<u8>)>,
}

/// All that [`super::SvnCli`] knows about signing in.
#[derive(Default)]
pub(super) struct Auth {
    store: Option<Store>,
    ask: Option<Arc<dyn Ask>>,
    state: Mutex<State>,
    answered: Condvar,
}

/// The right to ask, for one request at a time.
struct Turn<'a> {
    auth: &'a Auth,
    about: String,
    yes: bool,
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut state = self.auth.state();
        state.turn += 1;
        state.asking = false;
        let answer = (state.turn, self.yes);
        state
            .answers
            .insert(std::mem::take(&mut self.about), answer);
        drop(state);
        self.auth.answered.notify_all();
    }
}

impl Auth {
    pub fn new(settings: Option<PathBuf>, ask: Option<Arc<dyn Ask>>) -> Auth {
        let store = Store::new(settings);
        if let Some(store) = store.as_ref().filter(|_| ask.is_some()) {
            store.clean();
        }
        Auth {
            store,
            ask,
            state: Mutex::default(),
            answered: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// For a command that doesn't ask a server.
    pub fn local(&self) -> Access {
        Access {
            settings: self.given(),
            ..Access::default()
        }
    }

    fn given(&self) -> Option<PathBuf> {
        Some(self.store.as_ref()?.given()?.to_path_buf())
    }

    /// Whether the user may be asked because of `error`.
    pub fn is_refusal(error: &SvnError) -> bool {
        matches!(error, SvnError::Failed(text) if Refusal::of(text).is_some())
    }

    /// Whether anything has to go with a command, so its repository has to be known.
    pub fn has_any(&self) -> bool {
        let state = self.state();
        !state.sign_ins.is_empty() || state.once.is_some()
    }

    /// The repository of `folder`, if it was looked up since its working copy changed.
    pub fn repository(&self, folder: &Path) -> Option<String> {
        let state = self.state();
        let (stamp, repository) = state.repositories.get(folder)?;
        (stamp.is_some() && Stamp::of(folder) == *stamp).then(|| repository.clone())
    }

    pub fn found_repository(&self, folder: &Path, stamp: Option<Stamp>, repository: &str) {
        let found = (stamp, repository.to_owned());
        self.state().repositories.insert(folder.to_owned(), found);
    }

    /// For a command that asks the server of `repository`, a URL.
    pub fn access(&self, repository: Option<String>) -> Access {
        let state = self.state();
        let server = repository.as_deref().and_then(Server::of);
        let once = state.once.as_ref().filter(|(_, servers)| {
            let key = server.map(|server| server.key());
            key.is_some_and(|key| servers.contains(&key))
        });
        Access {
            turn: state.turn,
            sign_in: repository
                .as_ref()
                .and_then(|r| state.sign_ins.get(r))
                .cloned(),
            settings: match once {
                Some((once, _)) => once.store().given().map(Path::to_path_buf),
                None => self.given(),
            },
            repository,
        }
    }

    /// A command with `access` went through. A password that Subversion has now is
    /// forgotten here.
    pub fn accepted(&self, access: &Access) {
        let (Some(repository), Some(sign_in)) = (&access.repository, &access.sign_in) else {
            return;
        };
        if !sign_in.remember.load(Ordering::Acquire) {
            return;
        }
        let saved = self.store.as_ref().map(|s| s.sign_ins(&sign_in.server));
        let mut saved = saved.unwrap_or_default().into_iter();
        let saved = saved.find(|s| s.user == sign_in.user && is_of(s, sign_in.realm.as_deref()));
        let Some(saved) = saved else {
            // The server did not ask for it this time.
            return;
        };
        let mut state = self.state();
        state.aside.remove(repository);
        if !saved.has_password {
            // The settings for this server don't let `svn` save it.
            sign_in.remember.store(false, Ordering::Release);
        } else if state
            .sign_ins
            .get(repository)
            .is_some_and(|now| Arc::ptr_eq(now, sign_in))
        {
            state.sign_ins.remove(repository);
        }
    }

    /// Waits until nobody else asks. `Err` has the answer that was given to another
    /// request in the meantime, if it was about the same.
    fn turn(
        &self,
        about: String,
        since: u64,
        cancel: &Cancel,
    ) -> Result<Result<Turn<'_>, bool>, SvnError> {
        let mut state = self.state();
        loop {
            if cancel.is_cancelled() {
                return Err(SvnError::Cancelled);
            }
            if !state.asking {
                break;
            }
            let waited = self.answered.wait_timeout(state, TICK);
            state = waited.unwrap_or_else(PoisonError::into_inner).0;
        }
        if let Some((turn, yes)) = state.answers.get(&about)
            && *turn > since
        {
            return Ok(Err(*yes));
        }
        state.asking = true;
        Ok(Ok(Turn {
            auth: self,
            about,
            yes: false,
        }))
    }

    /// A command with `access` ended with `error`. `Ok` is that it can run again, because
    /// the user signed in or trusts the certificate. `Err` has what to tell.
    pub fn settle(
        &self,
        access: &Access,
        error: SvnError,
        cancel: &Cancel,
    ) -> Result<(), SvnError> {
        let SvnError::Failed(text) = &error else {
            return Err(error);
        };
        let (Some(refusal), Some(repository), Some(ask), Some(store)) = (
            Refusal::of(text),
            access.repository.as_deref(),
            self.ask.as_deref(),
            self.store.as_ref(),
        ) else {
            return Err(error);
        };
        let Some(server) = Server::of(repository) else {
            return Err(error);
        };
        let settled = match refusal {
            Refusal::SignIn => {
                let none = text.contains("Can't get username or password");
                self.sign_in(ask, store, &server, access, cancel, |has_password| {
                    if access.sign_in.is_some() {
                        Why::Wrong
                    } else if has_password && !none {
                        Why::SavedWrong
                    } else {
                        Why::Needed
                    }
                })?
            }
            Refusal::Certificate(None) => {
                return Err(SvnError::Failed(format!(
                    "{text}\nSubversion found a problem that Ultra SVN doesn't know, so it can't be trusted here."
                )));
            }
            Refusal::Certificate(Some(problems)) => {
                match self.certificate(ask, store, &server, access, problems, cancel)? {
                    Ok(settled) => settled,
                    Err(why) => return Err(SvnError::Failed(format!("{text}\n{why}"))),
                }
            }
        };
        if settled { Ok(()) } else { Err(error) }
    }

    /// Asks for another sign-in for `repository`, before anything was refused.
    pub fn sign_in_again(&self, repository: String, cancel: &Cancel) -> Result<bool, SvnError> {
        let access = self.access(Some(repository));
        let server = access.repository.as_deref().and_then(Server::of);
        let (Some(ask), Some(store), Some(server)) = (&self.ask, &self.store, server) else {
            return Ok(false);
        };
        self.sign_in(&**ask, store, &server, &access, cancel, |_| Why::Other)
    }

    fn sign_in(
        &self,
        ask: &dyn Ask,
        store: &Store,
        server: &Server,
        access: &Access,
        cancel: &Cancel,
        why: impl Fn(bool) -> Why,
    ) -> Result<bool, SvnError> {
        let Some(repository) = access.repository.clone() else {
            return Ok(false);
        };
        let mut turn = match self.turn(repository.clone(), access.turn, cancel)? {
            Ok(turn) => turn,
            Err(answer) => return Ok(answer),
        };
        let key = server.key();
        let known = self.trusted(store, &key).map(|trusted| trusted.certificate);
        let realm = probe::realm(server, known.as_deref());

        let mut state = self.state();
        // A wrong sign-in is not used again, and what it took the place of comes back.
        if let Some(aside) = state.aside.remove(&repository) {
            store::put_back(aside);
        }
        let old = access.sign_in.as_ref();
        let is_wrong = old.is_some() && why(false) == Why::Wrong;
        let before = match is_wrong {
            true => old.and_then(|old| old.before.clone()),
            false => old.cloned(),
        };
        if is_wrong {
            state.sign_ins.remove(&repository);
        }
        // Another repository of the same server may have the same sign-in.
        let same = state.sign_ins.values().find(|other| {
            other.server == key
                && other.realm.is_some()
                && other.realm == realm
                && old.is_none_or(|old| !Arc::ptr_eq(old, other))
        });
        if let Some(same) = same.filter(|_| why(false) != Why::Other).cloned() {
            state.sign_ins.insert(repository, same);
            turn.yes = true;
            drop(state);
            return Ok(true);
        }
        drop(state);

        let mut saved = store.sign_ins(&key);
        saved.retain(|s| is_of(s, realm.as_deref()));
        let saved = match saved.as_slice() {
            [saved] => Some(saved),
            _ => None,
        };
        let user = old
            .map(|old| old.user.clone())
            .or_else(|| saved.map(|s| s.user.clone()))
            .or_else(|| server.user.clone());
        let allowed = store.allowed();
        let mut question = SignInQuestion {
            server: server.title(),
            realm: realm.clone(),
            user: user.unwrap_or_default(),
            why: why(saved.is_some_and(|s| s.has_password)),
            remember: old.is_some_and(|old| old.remember.load(Ordering::Acquire)),
            can_remember: allowed.passwords,
        };
        let (user, password, remember) = loop {
            let reply = ask.ask(Question::SignIn(question.clone()), cancel);
            if cancel.is_cancelled() {
                return Err(SvnError::Cancelled);
            }
            let Reply::SignIn {
                user,
                password,
                remember,
            } = reply
            else {
                if let Some(before) = before.filter(|_| is_wrong) {
                    self.state().sign_ins.insert(repository, before);
                }
                return Ok(false);
            };
            if names::encode(&user).is_some() && !user.is_empty() {
                break (user, password, remember && allowed.passwords);
            }
            question.why = Why::Name;
            question.user = user;
            question.remember = remember;
        };
        let mut state = self.state();
        // `svn` would not add a password to a name that it has saved alone.
        if remember && let Some(aside) = saved.and_then(|saved| store.set_aside(saved)) {
            state.aside.insert(repository.clone(), aside);
        }
        let sign_in = SignIn {
            server: key,
            realm,
            user,
            password,
            remember: AtomicBool::new(remember),
            before,
        };
        state.sign_ins.insert(repository, Arc::new(sign_in));
        turn.yes = true;
        Ok(true)
    }

    /// What the user trusts for the server `key`, for now or for good.
    fn trusted(&self, store: &Store, key: &str) -> Option<Trusted> {
        let state = self.state();
        let once = state.once.as_ref();
        let once = once.filter(|(_, servers)| servers.iter().any(|server| server == key));
        once.and_then(|(once, _)| once.store().trusted(key))
            .or_else(|| store.trusted(key))
    }

    /// The inner `Err` says why the user can't be asked.
    fn certificate(
        &self,
        ask: &dyn Ask,
        store: &Store,
        server: &Server,
        access: &Access,
        problems: Vec<CertificateProblem>,
        cancel: &Cancel,
    ) -> Result<Result<bool, String>, SvnError> {
        let key = server.key();
        let mut turn = match self.turn(key.clone(), access.turn, cancel)? {
            Ok(turn) => turn,
            Err(answer) => return Ok(Ok(answer)),
        };
        let Some(certificate) = probe::certificate(server) else {
            return Ok(Err(
                "Ultra SVN could not read the certificate itself, so it can't be trusted here. If Subversion uses a proxy for this server, accept it once with svn.".to_owned(),
            ));
        };
        let bits = problems.iter().fold(0, |bits, p| bits | p.known_as().0);
        let before = match self.trusted(store, &key) {
            None => Before::Nothing,
            Some(old) if old.certificate != certificate.encoded => Before::Another,
            Some(old) if bits & !old.problems != 0 => Before::FewerProblems,
            // `svn` would have accepted this one, so it saw another.
            Some(_) => {
                return Ok(Err(
                    "The server showed Subversion another certificate than the one you trust, but not Ultra SVN. Try again."
                        .to_owned(),
                ));
            }
        };
        let allowed = store.allowed();
        let trusted = Trusted {
            certificate: certificate.encoded.clone(),
            problems: bits,
        };
        let question = CertificateQuestion {
            server: server.title(),
            certificate,
            problems,
            before,
            can_trust_once: allowed.once,
            can_trust_always: allowed.certificates,
        };
        let reply = ask.ask(Question::Certificate(question), cancel);
        if cancel.is_cancelled() {
            return Err(SvnError::Cancelled);
        }
        let Reply::Trust { always } = reply else {
            return Ok(Ok(false));
        };
        let kept = if always {
            self.trust_always(store, &key, &trusted, allowed.certificates)
        } else {
            self.trust_once(store, &key, &trusted, allowed.once)
        };
        if let Err(error) = kept {
            return Ok(Err(format!("The certificate could not be kept: {error}")));
        }
        turn.yes = true;
        Ok(Ok(true))
    }

    fn trust_always(
        &self,
        store: &Store,
        key: &str,
        trusted: &Trusted,
        allowed: bool,
    ) -> std::io::Result<()> {
        if !allowed {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        store.trust(key, trusted)?;
        if let Some((_, servers)) = &mut self.state().once {
            servers.retain(|server| server != key);
        }
        Ok(())
    }

    fn trust_once(
        &self,
        store: &Store,
        key: &str,
        trusted: &Trusted,
        allowed: bool,
    ) -> std::io::Result<()> {
        if !allowed {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        let mut state = self.state();
        if state.once.is_none() {
            state.once = Some((Once::new(store)?, Vec::new()));
        }
        if let Some((once, servers)) = &mut state.once {
            once.store().trust(key, trusted)?;
            if !servers.iter().any(|server| server == key) {
                servers.push(key.to_owned());
            }
        }
        Ok(())
    }
}

impl Drop for Auth {
    fn drop(&mut self) {
        for (_, aside) in self.state().aside.drain() {
            store::put_back(aside);
        }
    }
}

/// Whether `saved` is for `realm`, or for any when that is not known.
fn is_of(saved: &store::Saved, realm: Option<&str>) -> bool {
    let of = saved.realm.split_once('>').map_or("", |(_, realm)| realm);
    realm.is_none_or(|realm| of.trim_start() == realm)
}

#[cfg(test)]
mod tests {
    use std::{sync::mpsc, thread};

    use super::*;

    const REPOSITORY: &str = "svn://127.0.0.1:1/repo";
    const REFUSED: &str = "E170001: Can't get username or password";

    /// Answers with what it is given, and counts the questions.
    struct Answers(Mutex<mpsc::Receiver<Reply>>, Mutex<Vec<Question>>);

    impl Ask for Answers {
        fn ask(&self, question: Question, _: &Cancel) -> Reply {
            self.1.lock().unwrap().push(question);
            self.0.lock().unwrap().recv().unwrap()
        }
    }

    fn auth() -> (tempfile::TempDir, Auth, mpsc::Sender<Reply>, Arc<Answers>) {
        let temp = tempfile::tempdir().unwrap();
        let (send, receive) = mpsc::channel();
        let answers = Arc::new(Answers(Mutex::new(receive), Mutex::default()));
        let auth = Auth::new(Some(temp.path().join("Subversion")), Some(answers.clone()));
        (temp, auth, send, answers)
    }

    fn ana() -> Reply {
        Reply::SignIn {
            user: "ana".to_owned(),
            password: Secret::new("right".to_owned()),
            remember: false,
        }
    }

    fn refused(auth: &Auth, access: &Access) -> Result<(), SvnError> {
        let error = SvnError::Failed(REFUSED.to_owned());
        auth.settle(access, error, &Cancel::default())
    }

    #[test]
    fn refusals_are_told_apart() {
        let sign_in = Some(Refusal::SignIn);
        for (text, expected) in [
            (REFUSED, sign_in.clone()),
            (
                "E170001: Authentication error from server: Password incorrect",
                sign_in.clone(),
            ),
            (
                "E215004: No more credentials or we tried too many times.",
                sign_in,
            ),
            ("E170001: Authorization failed", None),
            ("E175013: Access to '/r' forbidden", None),
            ("E730061: refused", None),
        ] {
            assert_eq!(Refusal::of(text), expected, "{text}");
            assert_eq!(
                is_forbidden(text),
                expected.is_none() && !text.contains("730061")
            );
        }
        let certificate = |words: &str| {
            Refusal::of(&format!(
                "E170013: Unable to connect\nE230001: Server SSL certificate verification failed: {words}\n"
            ))
        };
        use CertificateProblem::*;
        assert_eq!(
            certificate("certificate has expired, issuer is not trusted"),
            Some(Refusal::Certificate(Some(vec![Expired, UnknownIssuer])))
        );
        assert_eq!(
            certificate("issuer is not trusted, and other reason(s)"),
            Some(Refusal::Certificate(None))
        );
    }

    #[test]
    fn requests_at_once_ask_once() {
        let (_temp, auth, send, answers) = auth();
        let accesses = [(); 4].map(|()| auth.access(Some(REPOSITORY.to_owned())));
        thread::scope(|scope| {
            let all = accesses
                .each_ref()
                .map(|access| scope.spawn(|| refused(&auth, access)));
            send.send(ana()).unwrap();
            for one in all {
                assert_eq!(one.join().unwrap(), Ok(()));
            }
        });
        assert_eq!(answers.1.lock().unwrap().len(), 1);
        let access = auth.access(Some(REPOSITORY.to_owned()));
        assert_eq!(access.password().unwrap().bytes(), b"right");
        let args = access.args();
        assert!(args.contains(&"ana".into()) && args.contains(&"--no-auth-cache".into()));
        assert!(!args.contains(&"right".into()));
        // Another repository doesn't get it.
        let other = auth.access(Some("svn://127.0.0.1:2/repo".to_owned()));
        assert!(other.password().is_none());
    }

    #[test]
    fn a_no_counts_for_those_that_waited_and_not_for_later_ones() {
        let (_temp, auth, send, answers) = auth();
        let early = auth.access(Some(REPOSITORY.to_owned()));
        send.send(Reply::Cancel).unwrap();
        assert!(refused(&auth, &early).is_err());
        // It began before the answer.
        assert!(refused(&auth, &early).is_err());
        assert_eq!(answers.1.lock().unwrap().len(), 1);
        send.send(ana()).unwrap();
        let later = auth.access(Some(REPOSITORY.to_owned()));
        assert_eq!(refused(&auth, &later), Ok(()));
        // It was wrong, so it is not used again.
        send.send(Reply::Cancel).unwrap();
        let wrong = auth.access(Some(REPOSITORY.to_owned()));
        assert!(refused(&auth, &wrong).is_err());
        assert!(!auth.has_any());
        let Some(Question::SignIn(last)) = answers.1.lock().unwrap().pop() else {
            panic!("no question");
        };
        assert_eq!((last.why, last.user.as_str()), (Why::Wrong, "ana"));
    }

    #[test]
    fn a_request_that_is_cancelled_stops_waiting() {
        let (_temp, auth, send, _) = auth();
        let access = auth.access(Some(REPOSITORY.to_owned()));
        let cancel = Cancel::default();
        thread::scope(|scope| {
            let first = scope.spawn(|| refused(&auth, &access));
            while !auth.state().asking {
                thread::yield_now();
            }
            let second = scope.spawn(|| {
                let error = SvnError::Failed(REFUSED.to_owned());
                auth.settle(&access, error, &cancel)
            });
            cancel.cancel();
            assert_eq!(second.join().unwrap(), Err(SvnError::Cancelled));
            send.send(Reply::Cancel).unwrap();
            assert!(first.join().unwrap().is_err());
        });
    }
}
