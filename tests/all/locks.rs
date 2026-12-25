//! Locks on a real server, with two who may write and one who may not.

use std::{
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use crate::common::{ANA, BEN, CAI, Fixture, client_of, server::Server};
use ultra_svn::svn::{
    Cancel, CommitProblem, Holder, Locked, Outcome, Refusal, SvnBackend, SvnCli, UpdateProblem,
};

/// The working copies of Ana and Cai, and their clients.
struct Two {
    fixture: Fixture,
    ana: SvnCli,
    cai: SvnCli,
    theirs: PathBuf,
    _server: Server,
}

const NAMES: [&str; 5] = [
    "a.txt",
    "b.txt",
    "icon@2x.txt",
    " with space é.txt",
    "日本.txt",
];

fn two() -> Two {
    let fixture = Fixture::empty();
    for name in NAMES {
        fixture.write(name, "text\n");
    }
    fixture.commit_all();
    let theirs = fixture.other();
    let server = fixture.protect("none");
    let url = format!("svn://127.0.0.1:{}", server.port);
    let who = ["--username", ANA.0, "--password", ANA.1, "--no-auth-cache"];
    let place = theirs.display().to_string();
    fixture.svn(&[&["relocate", &url, &place][..], &who].concat());
    Two {
        ana: client_of(ANA),
        cai: client_of(CAI),
        theirs,
        fixture,
        _server: server,
    }
}

fn paths(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn held(svn: &SvnCli, root: &Path) -> Vec<String> {
    let status = svn.look(root, &Cancel::default()).unwrap();
    status.held.into_iter().map(|held| held.path).collect()
}

fn locks(svn: &SvnCli, root: &Path) -> Vec<Locked> {
    svn.incoming(root, &Cancel::default()).unwrap().locks
}

fn read_only(path: PathBuf) -> bool {
    fs::metadata(path).unwrap().permissions().readonly()
}

fn commit(two: &Two, name: &str, keep: bool) -> Result<Option<u64>, CommitProblem> {
    let root = &two.fixture.wc;
    let changes = two.ana.status(root, &Cancel::default()).unwrap();
    let ticked: Vec<_> = changes.into_iter().filter(|c| c.path == name).collect();
    two.ana
        .commit(root, &ticked, "m", keep, &|_| {})
        .map(|done| done.revision)
        .map_err(|error| error.problem)
}

#[test]
fn files_are_locked_and_released_whatever_their_names() {
    let two = two();
    let root = &two.fixture.wc;
    let all = paths(&NAMES);
    let done = two.ana.lock(root, &all, "Drawing\nit é").unwrap();
    assert_eq!((done.done.len(), done.refused), (5, vec![]));
    let status = two.ana.look(root, &Cancel::default()).unwrap();
    assert_eq!(status.held.len(), 5);
    assert_eq!(status.held[0].lock.comment, "Drawing\nit é");
    // Cai sees whose they are.
    let seen = locks(&two.cai, &two.theirs);
    assert_eq!(seen.len(), 5);
    assert!(seen.iter().all(|l| l.holder == Holder::Other
        && l.lock.owner == "ana"
        && l.lock.comment == "Drawing\nit é"
        && !l.lock.created.is_empty()));

    let again = two.ana.lock(root, &all[..1], "").unwrap();
    assert_eq!(again.refused, [(all[0].clone(), Refusal::Already)]);
    let done = two.ana.unlock(root, &all).unwrap();
    assert_eq!((done.done.len(), done.refused), (5, vec![]));
    assert_eq!(held(&two.ana, root), Vec::<String>::new());
    // Releasing what is not locked is done already.
    let done = two.ana.unlock(root, &all[..1]).unwrap();
    assert_eq!(done.done, all[..1]);
}

#[test]
fn a_refused_lock_says_who_has_it_and_the_others_are_locked() {
    let two = two();
    let root = &two.fixture.wc;
    two.cai
        .lock(&two.theirs, &paths(&["b.txt"]), "Mine for today")
        .unwrap();
    fs::create_dir(root.join("folder")).unwrap();
    two.fixture.write("loose.txt", "loose");
    two.fixture.write("added.txt", "added");
    two.fixture.svn(&["add", "folder", "added.txt"]);
    let all = ["a.txt", "b.txt", "folder", "loose.txt", "added.txt"];
    let done = two.ana.lock(root, &paths(&all), "").unwrap();
    assert_eq!(done.done, ["a.txt"]);
    let refusal = |name: &str| {
        let mut refused = done.refused.iter();
        let found = refused.find(|(path, _)| path == name).unwrap();
        found.1.clone()
    };
    let Refusal::Locked(lock) = refusal("b.txt") else {
        panic!("{:?}", done.refused);
    };
    assert_eq!((&*lock.owner, &*lock.comment), ("cai", "Mine for today"));
    assert_eq!(refusal("folder"), Refusal::Folder);
    assert_eq!(refusal("loose.txt"), Refusal::NotCommitted);
    assert_eq!(refusal("added.txt"), Refusal::NotCommitted);
    assert_eq!(held(&two.ana, root), ["a.txt"]);

    // Committing the file of someone else.
    two.fixture.write("b.txt", "mine\n");
    assert_eq!(commit(&two, "b.txt", false), Err(CommitProblem::FileLocked));
}

#[test]
fn a_file_that_is_out_of_date_is_not_locked() {
    let two = two();
    fs::write(two.theirs.join("a.txt"), "newer\n").unwrap();
    let changes = two.cai.status(&two.theirs, &Cancel::default()).unwrap();
    two.cai
        .commit(&two.theirs, &changes, "m", false, &|_| {})
        .unwrap();
    let done = two.ana.lock(&two.fixture.wc, &paths(&["a.txt"]), "");
    assert_eq!(
        done.unwrap().refused,
        [("a.txt".to_owned(), Refusal::OutOfDate)]
    );
}

#[test]
fn a_lock_is_taken_over_and_its_owner_learns_it() {
    let two = two();
    let root = &two.fixture.wc;
    let name = paths(&["a.txt", "b.txt"]);
    two.ana.lock(root, &name, "Ana's").unwrap();
    let shown = locks(&two.cai, &two.theirs);
    let done = two.cai.take_over(&two.theirs, &shown, "Cai's").unwrap();
    assert_eq!(done.done, name);
    assert_eq!(held(&two.cai, &two.theirs), name);

    let seen = locks(&two.ana, root);
    assert_eq!(seen[0].holder, Holder::TookOver);
    assert_eq!(
        (&*seen[0].lock.owner, &*seen[0].lock.comment),
        ("cai", "Cai's")
    );
    two.fixture.write("a.txt", "mine\n");
    assert_eq!(commit(&two, "a.txt", false), Err(CommitProblem::LockTaken));
    assert_eq!(two.fixture.read("a.txt"), "mine\n");

    // An update says it too.
    let never = Cancel::default();
    let incoming = two.ana.incoming(root, &never).unwrap();
    let updated = two
        .ana
        .update(root, ".", &incoming, &never, &|_| {})
        .unwrap();
    assert_eq!(updated.lost, name);
    assert_eq!(held(&two.ana, root), Vec::<String>::new());

    // And back, also when the copy still believes that it has the lock.
    let shown = locks(&two.ana, root);
    two.ana.take_over(root, &shown[..1], "").unwrap();
    let stale = locks(&two.cai, &two.theirs);
    assert_eq!(stale[0].holder, Holder::TookOver);
    let done = two.cai.take_over(&two.theirs, &stale[..1], "").unwrap();
    assert_eq!(done.done, ["a.txt"]);
}

#[test]
fn a_lock_is_broken() {
    let two = two();
    let root = &two.fixture.wc;
    two.ana.lock(root, &paths(&["a.txt"]), "").unwrap();
    let shown = locks(&two.cai, &two.theirs);
    let done = two.cai.break_locks(&two.theirs, &shown).unwrap();
    assert_eq!(done.done, ["a.txt"]);
    assert_eq!(locks(&two.cai, &two.theirs), []);
    assert_eq!(locks(&two.ana, root)[0].holder, Holder::Broken);
    // Releasing it only tidies up here.
    let done = two.ana.unlock(root, &paths(&["a.txt"])).unwrap();
    assert_eq!(done.done, ["a.txt"]);
    assert_eq!(locks(&two.ana, root), []);
}

#[test]
fn only_the_lock_that_was_shown_is_taken_or_broken() {
    let two = two();
    let root = &two.fixture.wc;
    let name = paths(&["a.txt"]);
    two.ana.lock(root, &name, "first").unwrap();
    let shown = locks(&two.cai, &two.theirs);
    two.ana.unlock(root, &name).unwrap();
    two.ana.lock(root, &name, "second").unwrap();
    let refused = [("a.txt".to_owned(), Refusal::Changed)];
    let done = two.cai.take_over(&two.theirs, &shown, "").unwrap();
    assert_eq!(done.refused, refused);
    let done = two.cai.break_locks(&two.theirs, &shown).unwrap();
    assert_eq!(done.refused, refused);
    assert_eq!(locks(&two.ana, root)[0].holder, Holder::Me);
}

#[test]
fn a_commit_releases_or_keeps_the_locks() {
    let two = two();
    let root = &two.fixture.wc;
    two.ana.lock(root, &paths(&["a.txt", "b.txt"]), "").unwrap();
    two.fixture.write("a.txt", "one\n");
    commit(&two, "a.txt", true).unwrap();
    assert_eq!(held(&two.ana, root), ["a.txt", "b.txt"]);
    two.fixture.write("a.txt", "two\n");
    commit(&two, "a.txt", false).unwrap();
    // Only what was committed.
    assert_eq!(held(&two.ana, root), ["b.txt"]);
}

#[test]
fn a_file_that_needs_a_lock_is_read_only_without_one() {
    let two = two();
    let root = &two.fixture.wc;
    let value = root.with_file_name("star");
    fs::write(&value, "*").unwrap();
    let value = value.display().to_string();
    let names = ["a.txt", "icon@2x.txt@"];
    two.fixture
        .svn(&[&["propset", "svn:needs-lock", "--file", &value][..], &names].concat());
    commit(&two, "a.txt", false).unwrap();
    commit(&two, "icon@2x.txt", false).unwrap();
    let never = Cancel::default();
    let found = two.ana.needing_lock(root, &never).unwrap();
    assert_eq!(found, ["a.txt", "icon@2x.txt"]);
    assert!(read_only(root.join("a.txt")));
    two.ana.lock(root, &paths(&["a.txt"]), "").unwrap();
    assert!(!read_only(root.join("a.txt")));
    two.ana.unlock(root, &paths(&["a.txt"])).unwrap();
    assert!(read_only(root.join("a.txt")));
}

#[test]
fn who_may_not_lock_is_told_so() {
    let two = two();
    let root = &two.theirs;
    let ben = client_of(BEN);
    let start = Instant::now();
    let error = ben.lock(root, &paths(&["a.txt"]), "").unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Forbidden, "{error}");
    // `svn` itself would never have ended.
    assert!(start.elapsed() < Duration::from_secs(20));
    let status = ben.look(root, &Cancel::default()).unwrap();
    assert!(!status.locked && status.held.is_empty());

    two.ana
        .lock(&two.fixture.wc, &paths(&["a.txt"]), "")
        .unwrap();
    let shown = locks(&ben, root);
    let error = ben.break_locks(root, &shown).unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Forbidden);
    let error = ben.take_over(root, &shown, "").unwrap_err();
    assert_eq!(error.problem, UpdateProblem::Forbidden);
    assert!(!ben.look(root, &Cancel::default()).unwrap().locked);
    assert_eq!(locks(&two.ana, &two.fixture.wc)[0].holder, Holder::Me);
}

#[test]
fn a_hook_refuses_in_its_own_words() {
    let two = two();
    let script = "@echo off\necho Not today 1>&2\nexit 1\n";
    two.fixture.hook("pre-lock", script);
    let done = two
        .ana
        .lock(&two.fixture.wc, &paths(&["a.txt", "b.txt"]), "")
        .unwrap();
    let words = || Refusal::Other("Not today".to_owned());
    assert_eq!(
        done,
        Outcome {
            done: vec![],
            refused: vec![("a.txt".to_owned(), words()), ("b.txt".to_owned(), words())]
        }
    );
}
