//! Cleaning up after an operation that was interrupted.

use std::{
    fmt, fs, io,
    path::{Path, PathBuf},
    sync::PoisonError,
};

use super::{
    Cancel, SvnCli, SvnError,
    cli::read_limited,
    files::{self, Sum, sum},
    in_use::{self, Use},
    revert::walk,
    stamp::{Stamp, database},
    steps,
};

/// What a cleanup did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cleaned {
    /// The files that it overwrote or removed, to finish what was interrupted.
    pub changed: Vec<String>,
    /// The folder with those files as they were.
    pub kept: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CleanupProblem {
    /// Another Subversion program is at work. The detail names it.
    InUse,
    /// Another program may be. The detail says why that is not known.
    Unsure,
    /// Another program has a file open that has to be written.
    FileInUse,
    /// No copy could be made of a file that may be overwritten.
    NotKept,
    Failed,
}

impl CleanupProblem {
    /// What happened and what to do about it.
    pub fn explanation(self) -> &'static str {
        match self {
            CleanupProblem::InUse => {
                "Another Subversion program is using this working copy. A cleanup now could damage it. Wait until that program is done, or close it, then try again."
            }
            CleanupProblem::Unsure => {
                "Another program may still be using this working copy. A cleanup during its work could damage the working copy. Make sure that no other Subversion program is at work on it."
            }
            CleanupProblem::FileInUse => {
                "Another program has a file open that the cleanup has to write. Close it there, then try again. Nothing is lost."
            }
            CleanupProblem::NotKept => {
                "Finishing the interrupted work may overwrite a file, and Ultra SVN couldn't keep a copy of it. So nothing was done."
            }
            CleanupProblem::Failed => "The cleanup failed.",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CleanupError {
    pub problem: CleanupProblem,
    pub detail: String,
}

impl CleanupError {
    fn new(problem: CleanupProblem, detail: impl ToString) -> CleanupError {
        CleanupError {
            problem,
            detail: detail.to_string(),
        }
    }
}

impl From<SvnError> for CleanupError {
    fn from(error: SvnError) -> CleanupError {
        let text = error.to_string();
        // Windows' errors for a file that is open elsewhere.
        let open = ["E720032", "E720005", "E720033"];
        let problem = match open.iter().any(|code| text.contains(code)) {
            true => CleanupProblem::FileInUse,
            false => CleanupProblem::Failed,
        };
        CleanupError::new(problem, text)
    }
}

impl fmt::Display for CleanupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}\n{}", self.problem.explanation(), self.detail)
    }
}

impl std::error::Error for CleanupError {}

/// Whether Subversion's error text says that the working copy is locked.
pub(super) fn is_locked(text: &str) -> bool {
    ["E155004", "E155037", "E200030", "E200033"]
        .iter()
        .any(|code| text.contains(code))
}

fn run(svn: &SvnCli, root: &Path) -> Result<(), SvnError> {
    let args = ["cleanup", "--non-interactive", "."];
    svn.run_in(Some(root), args, &Cancel::default(), read_limited)
        .map(drop)
}

/// Cleans up after a command of this app that failed or was stopped. It is not done when
/// another program is at work, or when the lock was there before the command.
pub(super) fn after(svn: &SvnCli, root: &Path, error: Option<&str>) -> Result<(), CleanupError> {
    if let Some(error) = error.filter(|error| is_locked(error)) {
        return Err(CleanupError::new(CleanupProblem::Failed, error));
    }
    if let Some(database) = database(root)
        && let Use::Subversion(names) = in_use::of(&database, &|id| svn.is_own(id))
    {
        return Err(CleanupError::new(CleanupProblem::InUse, names.join(", ")));
    }
    Ok(run(svn, root)?)
}

/// A file that the cleanup may change, as it was before.
struct AtRisk {
    path: String,
    sum: Sum,
}

pub(super) fn cleanup(
    svn: &SvnCli,
    root: &Path,
    sure: bool,
    kept: &Path,
) -> Result<Cleaned, CleanupError> {
    use CleanupProblem::{Failed, InUse, NotKept, Unsure};
    let missing = || CleanupError::new(Failed, "The working copy's database was not found.");
    let database = database(root).ok_or_else(missing)?;
    match in_use::of(&database, &|id| svn.is_own(id)) {
        Use::Nobody => {}
        Use::Subversion(names) => return Err(CleanupError::new(InUse, names.join(", "))),
        Use::Unsure(_) if sure => {}
        Use::Unsure(why) => return Err(CleanupError::new(Unsure, why)),
    }
    let top = database.ancestors().nth(2).ok_or_else(missing)?;
    let paths = match steps::threatened(&database) {
        Ok(paths) => paths,
        Err(_) if sure => Vec::new(),
        Err(why) => {
            let why = format!(
                "Ultra SVN can't read what the interrupted operation still has to do. A file that it was changing may be overwritten. {why}"
            );
            return Err(CleanupError::new(Unsure, why));
        }
    };
    let not_kept = |error: io::Error| CleanupError::new(NotKept, error);
    let at_risk = at_risk(top, &paths).map_err(not_kept)?;
    let folder = match at_risk.is_empty() {
        true => None,
        false => Some(files::new_kept(kept, "Cleanup").map_err(not_kept)?),
    };
    if let Some(folder) = &folder {
        let copied = at_risk.iter().try_for_each(|file| {
            files::copy(&top.join(&file.path), &folder.join(&file.path))?;
            match sum(&folder.join(&file.path))? == file.sum {
                true => Ok(()),
                false => Err(io::Error::other(format!(
                    "{} changed meanwhile.",
                    file.path
                ))),
            }
        });
        if let Err(error) = copied {
            let _ = fs::remove_dir_all(folder);
            return Err(not_kept(error));
        }
    }

    let before = Stamp::of(root);
    let result = run(svn, root);
    if result.is_ok() {
        // It finishes what was in the database already. So what the server was asked
        // before it is still right.
        *svn.refused.lock().unwrap_or_else(PoisonError::into_inner) = before.zip(Stamp::of(root));
    }
    let changed: Vec<String> = at_risk
        .into_iter()
        .filter(|file| sum(&top.join(&file.path)).ok() != Some(file.sum))
        .map(|file| file.path)
        .collect();
    let kept = folder.filter(|folder| {
        if changed.is_empty() {
            let _ = fs::remove_dir_all(folder);
        }
        !changed.is_empty()
    });
    match result {
        Ok(()) => Ok(Cleaned { changed, kept }),
        Err(error) => {
            let mut error = CleanupError::from(error);
            if let Some(kept) = kept {
                error.detail += &format!(
                    "\nThe versions from before of {} are kept in {}.",
                    changed.join(", "),
                    kept.display()
                );
            }
            Err(error)
        }
    }
}

/// The files at `paths`, or in the folders there, from `top`.
fn at_risk(top: &Path, paths: &[String]) -> io::Result<Vec<AtRisk>> {
    let mut found = Vec::new();
    for path in paths.iter().filter(|p| !p.is_empty()) {
        // Never out of the working copy, and never Subversion's own files.
        let inside = Path::new(path)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(name) if name != ".svn"));
        if inside {
            walk(&top.join(path), &mut found)?;
        }
    }
    found.sort();
    found.dedup();
    let files = found.into_iter().map(|file| {
        let path = file.strip_prefix(top).unwrap_or(&file).to_string_lossy();
        Ok(AtRisk {
            path: path.replace('\\', "/"),
            sum: sum(&file)?,
        })
    });
    files.collect()
}
