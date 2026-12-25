//! Cleaning up real working copies that an interrupted `svn` left.

use std::fs;

use crate::common::{Fixture, client};
use tempfile::TempDir;
use ultra_svn::svn::{
    Cancel, ChangeKind, Cleaned, CleanupError, CleanupProblem, CommitProblem, RevertProblem, Seen,
    SvnBackend, UpdateProblem, covered,
};

fn cleanup(fixture: &Fixture, sure: bool) -> (Result<Cleaned, CleanupError>, TempDir) {
    let kept = tempfile::tempdir().unwrap();
    (client().cleanup(&fixture.wc, sure, kept.path()), kept)
}

fn is_locked(fixture: &Fixture) -> bool {
    let status = client().look(&fixture.wc, &Cancel::default()).unwrap();
    status.locked
}

fn fixture() -> Fixture {
    let fixture = Fixture::empty();
    fixture.write("a.txt", "a\n");
    fixture.write("d.txt", "d\n");
    fixture.commit_all();
    fixture.write("a.txt", "mine\n");
    fixture
}

#[test]
fn a_stopped_update_is_cleaned_up_and_goes_on() {
    let fixture = fixture();
    fixture.write("loose.txt", "loose\n");
    let mut halfway = fixture.update_halfway();
    halfway.cut_off();
    assert!(is_locked(&fixture));

    // Everything that writes says so, and changes nothing.
    let svn = client();
    let never = Cancel::default();
    let changes = svn.status(&fixture.wc, &never).unwrap();
    let mine = changes.iter().find(|c| c.path == "a.txt").unwrap();
    let error = svn
        .commit(&fixture.wc, std::slice::from_ref(mine), "m", false, &|_| {})
        .unwrap_err();
    assert_eq!(error.problem, CommitProblem::WorkingCopyLocked);
    let items: Vec<_> = covered(&changes, "a.txt")
        .iter()
        .map(|at| changes[*at].clone())
        .collect();
    let kept = tempfile::tempdir().unwrap();
    let seen = Seen::of(&fixture.wc.join("a.txt"));
    let error = svn
        .revert(&fixture.wc, "a.txt", &items, &seen, kept.path())
        .unwrap_err();
    assert_eq!(error.problem, RevertProblem::WorkingCopyLocked);
    let incoming = svn.incoming(&fixture.wc, &never).unwrap();
    let update = || svn.update(&fixture.wc, ".", &incoming, &never, &|_| {});
    assert_eq!(
        update().unwrap_err().problem,
        UpdateProblem::WorkingCopyLocked
    );
    // None of that took the lock away by itself.
    assert!(is_locked(&fixture));
    assert_eq!(fixture.read("a.txt"), "mine\n");

    let incoming = svn.incoming(&fixture.wc, &never).unwrap();
    let done = svn.cleanup(&fixture.wc, false, kept.path()).unwrap();
    assert_eq!(done, Cleaned::default());
    assert!(!is_locked(&fixture));
    // Nothing else happened since the server was asked, so its answer still counts.
    svn.update(&fixture.wc, ".", &incoming, &never, &|_| {})
        .unwrap();
    let left = svn.status(&fixture.wc, &never).unwrap();
    let left: Vec<_> = left.iter().map(|c| (&*c.path, c.kind)).collect();
    assert_eq!(
        left,
        [
            ("a.txt", ChangeKind::Modified),
            ("loose.txt", ChangeKind::Unversioned)
        ]
    );
    assert_eq!(fixture.read("a.txt"), "mine\n");
}

#[test]
fn a_cleanup_never_runs_beside_another_svn() {
    let fixture = fixture();
    let mut halfway = fixture.update_halfway();
    for sure in [false, true] {
        let (result, _kept) = cleanup(&fixture, sure);
        let error = result.unwrap_err();
        assert_eq!(error.problem, CleanupProblem::InUse);
        assert!(error.detail.contains("svn"), "{}", error.detail);
    }
    assert!(is_locked(&fixture));
    halfway.cut_off();
    cleanup(&fixture, false).0.unwrap();
    assert!(!is_locked(&fixture));
}

#[test]
fn another_program_is_a_question() {
    let fixture = fixture();
    let held = fs::File::open(fixture.wc.join(".svn").join("wc.db")).unwrap();
    let error = cleanup(&fixture, false).0.unwrap_err();
    assert_eq!(error.problem, CleanupProblem::Unsure);
    assert!(error.detail.contains("has it open"), "{}", error.detail);
    cleanup(&fixture, true).0.unwrap();
    drop(held);
    cleanup(&fixture, false).0.unwrap();
}

#[test]
fn what_a_cleanup_removes_is_kept() {
    let fixture = fixture();
    fixture.leave_a_removal("d.txt");
    // The user goes on with a file that is about to go.
    fixture.write("d.txt", "written later\n");
    fixture.write("loose.txt", "loose\n");
    let (result, _kept) = cleanup(&fixture, false);
    let done = result.unwrap();
    assert_eq!(done.changed, ["d.txt"]);
    assert!(!fixture.wc.join("d.txt").exists());
    let copy = done.kept.unwrap().join("d.txt");
    assert_eq!(fs::read_to_string(copy).unwrap(), "written later\n");
    assert_eq!(fixture.read("a.txt"), "mine\n");
    assert_eq!(fixture.read("loose.txt"), "loose\n");
}

#[test]
fn a_file_that_is_open_can_be_tried_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let fixture = fixture();
    fixture.leave_a_removal("d.txt");
    let mut options = fs::OpenOptions::new();
    let held = options.read(true).share_mode(1);
    let held = held.open(fixture.wc.join("d.txt")).unwrap();
    let error = cleanup(&fixture, false).0.unwrap_err();
    assert_eq!(error.problem, CleanupProblem::FileInUse, "{error}");
    drop(held);
    cleanup(&fixture, false).0.unwrap();
    assert!(!is_locked(&fixture));
}

#[test]
fn a_cleanup_without_an_error_changes_nothing() {
    let fixture = Fixture::new();
    fixture.write("loose.txt", "loose\n");
    let before = fixture.svn(&["status"]);
    let (result, kept) = cleanup(&fixture, false);
    assert_eq!(result.unwrap(), Cleaned::default());
    assert_eq!(fixture.svn(&["status"]), before);
    assert_eq!(fs::read_dir(kept.path()).unwrap().count(), 0);
    // Also from a folder in the working copy.
    let svn = client();
    svn.cleanup(&fixture.wc.join("src"), false, kept.path())
        .unwrap();
}
