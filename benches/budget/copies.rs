//! The generated working copies.
//!
//! `svn import` is slow, so 100 files are imported and copied on the server until
//! there are 100,000, which are then checked out.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
    thread,
};

/// Files in each folder.
const FILES: usize = 100;
/// Lines in each file.
const LINES: usize = 20;
/// The 1 MB file, and the change that is listed before it.
const BIG: &str = "big.txt";
const FIRST: &str = "a.txt";

/// The working copies, by how many files they have.
pub const SIZES: [(&str, &str); 3] = [("1,000", "p00"), ("20,000", "p20"), ("100,000", "p99")];

pub struct Copies {
    root: PathBuf,
    keep: bool,
}

impl Copies {
    /// Makes the working copies in `root`, or takes the ones that `keep` left there.
    pub fn make(root: PathBuf, keep: bool) -> io::Result<Copies> {
        let copies = Copies { root, keep };
        if copies.path("ready").exists() {
            if copies.path("changed").exists() {
                eprintln!("Undoing the changes of the last run…");
                copies.svn(&["revert", "--recursive", "--quiet", "100,000"])?;
                fs::remove_file(copies.path("changed"))?;
            }
            return Ok(copies);
        }
        // Only ever a folder this program made: `root` is its own in the target folder.
        if copies.root.exists() {
            fs::remove_dir_all(&copies.root)?;
        }
        fs::create_dir_all(&copies.root)?;
        copies.fill_repository()?;
        eprintln!("Checking out…");
        thread::scope(|scope| {
            let running: Vec<_> = SIZES
                .iter()
                .map(|(name, folder)| {
                    let url = copies.url(&format!("sizes/{folder}"));
                    let copies = &copies;
                    scope.spawn(move || copies.svn(&["checkout", "--quiet", &url, name]))
                })
                .collect();
            running
                .into_iter()
                .try_for_each(|r| r.join().expect("a checkout"))
        })?;
        copies.make_big()?;
        fs::write(copies.path("ready"), "")?;
        Ok(copies)
    }

    fn fill_repository(&self) -> io::Result<()> {
        eprintln!("Making the repository…");
        let program = svn_program().with_file_name("svnadmin.exe");
        run(Command::new(program).arg("create").arg(self.path("repo")))?;
        let seed = self.path("seed");
        fs::create_dir(&seed)?;
        for at in 0..FILES {
            let file = seed.join(format!("file{at:02}.txt"));
            fs::write(file, seed_line(at).repeat(LINES))?;
        }
        self.svn(&[
            "import",
            "--quiet",
            "-m",
            "Add files",
            "seed",
            &self.url("seed"),
        ])?;
        // 10 folders of 100 files make a part, and the sizes are 1, 20 and 100 parts.
        let part: Vec<_> = (0..10)
            .map(|at| ("seed".to_owned(), format!("part/d{at}")))
            .collect();
        self.copy_all(&["part", "sizes", "sizes/p20", "sizes/p99"], &part)?;
        let mut parts = vec![("part".to_owned(), "sizes/p00".to_owned())];
        for (size, count) in [("p20", 20), ("p99", 100)] {
            parts
                .extend((0..count).map(|at| ("part".to_owned(), format!("sizes/{size}/p{at:02}"))));
        }
        self.copy_all(&[], &parts)
    }

    /// Makes `folders` and the `copies` in one commit.
    fn copy_all(&self, folders: &[&str], copies: &[(String, String)]) -> io::Result<()> {
        let mut command = Command::new(svn_program().with_file_name("svnmucc.exe"));
        command.args(["--non-interactive", "-m", "Copy files", "--root-url"]);
        command.arg(self.url(""));
        for folder in folders {
            command.args(["mkdir", folder]);
        }
        for (from, to) in copies {
            command.args(["cp", "HEAD", from, to]);
        }
        run(&mut command)
    }

    /// A small working copy with two changes: a short file, and one of 1 MB with a
    /// changed line in every hundred.
    fn make_big(&self) -> io::Result<()> {
        let big = self.big();
        self.svn(&["mkdir", "--quiet", "-m", "Add files", &self.url("big")])?;
        self.svn(&["checkout", "--quiet", &self.url("big"), "big"])?;
        let lines: Vec<String> = (0..16_000)
            .map(|at| format!("line {at:05}: the quick brown fox jumps over the lazy dog, twice\n"))
            .collect();
        fs::write(big.join(BIG), lines.concat())?;
        fs::write(big.join(FIRST), "one\n")?;
        self.svn(&["add", "--quiet", "big/big.txt", "big/a.txt"])?;
        self.svn(&["commit", "--quiet", "-m", "Add files", "big"])?;
        let changed: String = lines
            .iter()
            .enumerate()
            .map(|(at, line)| match at % 100 {
                50 => line.replace("quick", "slow"),
                _ => line.clone(),
            })
            .collect();
        fs::write(big.join(BIG), changed)?;
        fs::write(big.join(FIRST), "two\n")
    }

    /// Changes 20 files in every 100 of the largest working copy.
    ///
    /// An edit that makes the file `longer` is found from its size. One that keeps the
    /// size makes Subversion compare the text, which is much slower.
    pub fn change(&self, longer: bool) -> io::Result<()> {
        fs::write(self.path("changed"), "")?;
        for part in 0..100 {
            for folder in 0..10 {
                let folder = self
                    .path("100,000")
                    .join(format!("p{part:02}"))
                    .join(format!("d{folder}"));
                for at in 0..20 {
                    let file = folder.join(format!("file{at:02}.txt"));
                    let line = seed_line(at);
                    let last = if longer {
                        format!("{line}one more line\n")
                    } else {
                        line.replace("lazy", "LAZY")
                    };
                    fs::write(file, line.repeat(LINES - 1) + &last)?;
                }
            }
        }
        Ok(())
    }

    pub fn big(&self) -> PathBuf {
        self.path("big")
    }

    pub fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn url(&self, path: &str) -> String {
        let repository = self.path("repo").display().to_string().replace('\\', "/");
        format!("file:///{repository}/{path}")
    }

    fn svn(&self, args: &[&str]) -> io::Result<()> {
        // Its own configuration, never the user's.
        run(Command::new(svn_program())
            .args(args)
            .args(["--non-interactive", "--config-dir"])
            .arg(self.path("config"))
            .current_dir(&self.root))
    }
}

impl Drop for Copies {
    fn drop(&mut self) {
        if self.keep {
            eprintln!("Kept in {}", self.root.display());
        } else if let Err(error) = fs::remove_dir_all(&self.root) {
            eprintln!("Could not remove {}: {error}", self.root.display());
        }
    }
}

/// `SELENE_SVN`, or TortoiseSVN's.
pub fn svn_program() -> PathBuf {
    env::var_os("SELENE_SVN").map_or_else(
        || Path::new(r"C:\Program Files\TortoiseSVN\bin\svn.exe").to_path_buf(),
        PathBuf::from,
    )
}

fn seed_line(at: usize) -> String {
    format!("file {at}: the quick brown fox jumps over the lazy dog\n")
}

fn run(command: &mut Command) -> io::Result<()> {
    let output = command.output()?;
    if output.status.success() {
        return Ok(());
    }
    let errors = String::from_utf8_lossy(&output.stderr);
    Err(io::Error::other(format!("{command:?}: {errors}")))
}
