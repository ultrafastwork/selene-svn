//! A throwaway repository and working copy made with the real `svn`.

pub mod server;
pub mod web;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::Duration,
};

use tempfile::TempDir;
use ultra_svn::svn::{Ask, Cancel, Question, Reply, Secret, SvnCli};

/// The client under test: `ULTRA_SVN`, or TortoiseSVN's.
pub fn svn_program() -> PathBuf {
    env::var_os("ULTRA_SVN").map_or_else(
        || PathBuf::from(r"C:\Program Files\TortoiseSVN\bin\svn.exe"),
        PathBuf::from,
    )
}

/// A folder for Subversion's settings that no test needs anything in. The user's own is
/// never read or written.
pub fn settings() -> PathBuf {
    Path::new(env!("CARGO_TARGET_TMPDIR")).join("subversion")
}

/// A client that asks nobody.
pub fn client() -> SvnCli {
    let client = SvnCli::at(svn_program()).unwrap();
    client.with(Some(settings()), None)
}

/// Signs in with the same name whenever it is asked.
struct Known(&'static str, &'static str);

impl Ask for Known {
    fn ask(&self, _: Question, _: &Cancel) -> Reply {
        Reply::SignIn {
            user: self.0.to_owned(),
            password: Secret::new(self.1.to_owned()),
            remember: false,
        }
    }
}

/// A client that signs in as `user`.
pub fn client_of((user, password): (&'static str, &'static str)) -> SvnCli {
    let client = SvnCli::at(svn_program()).unwrap();
    let known = std::sync::Arc::new(Known(user, password));
    client.with(Some(settings()), Some(known))
}

/// An `svn update` that is halfway and gets no further.
pub struct Halfway {
    update: Child,
    relay: server::Relay,
    _server: server::Server,
}

impl Halfway {
    /// Ends it, which leaves the working copy locked.
    pub fn cut_off(&mut self) {
        let _ = self.update.kill();
        let _ = self.update.wait();
        // The server answers again.
        self.relay.release();
    }
}

impl Drop for Halfway {
    fn drop(&mut self) {
        self.cut_off();
    }
}

/// Who may do what on the server of [`Fixture::protect`].
pub const ANA: (&str, &str) = ("ana", "right pä ss");
/// Knows the way in, but may only read.
pub const BEN: (&str, &str) = ("ben", "ben's word");
/// May write too.
pub const CAI: (&str, &str) = ("cai", "cai-secret");

pub struct Fixture {
    temp: TempDir,
    config: PathBuf,
    pub wc: PathBuf,
}

impl Fixture {
    /// A working copy of an empty repository.
    pub fn empty() -> Fixture {
        Fixture::named("wc & co")
    }

    /// A working copy of an empty repository, in a folder called `name`.
    pub fn named(name: &str) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let repository = temp.path().join("repo");
        let fixture = Fixture {
            config: temp.path().join("config"),
            wc: temp.path().join(name),
            temp,
        };
        let admin = svn_program().with_file_name("svnadmin.exe");
        run(Command::new(admin).arg("create").arg(&repository));
        let url = format!(
            "file:///{}",
            repository.display().to_string().replace('\\', "/")
        );
        // `svn` may not be able to read the name as an argument.
        fixture.svn(&["checkout", &url, "plain"]);
        fs::rename(fixture.temp.path().join("plain"), &fixture.wc).unwrap();
        fixture
    }

    /// A working copy with every kind of change Ultra SVN shows.
    pub fn new() -> Fixture {
        let fixture = Fixture::empty();
        fs::create_dir(fixture.wc.join("src")).unwrap();
        fixture.write("src/main.rs", "fn main() {\n    old();\n}\n");
        fixture.write("icon@2x.txt", "one\n");
        fixture.write("gone.txt", "gone\n");
        fixture.write("missing.txt", "missing\n");
        fixture.write("props@1.txt", "props\n");
        fixture.write("same.txt", "same\n");
        fixture.write("data.bin", "a\0b");
        for path in [
            "src",
            "icon@2x.txt@",
            "gone.txt",
            "missing.txt",
            "props@1.txt@",
            "same.txt",
            "data.bin",
        ] {
            fixture.svn(&["add", path]);
        }
        fixture.svn(&["commit", "-m", "start"]);
        fixture.svn(&["update"]);

        fixture.write("src/main.rs", "fn main() {\n    new();\n}\n");
        fixture.write("icon@2x.txt", "two\n");
        fixture.write("data.bin", "a\0c");
        fixture.write("naïve 日本.txt", "héllo\n");
        fixture.write("added.txt", "added\n");
        fixture.svn(&["add", "added.txt"]);
        fixture.svn(&["delete", "gone.txt"]);
        fixture.svn(&["propset", "color", "blue", "props@1.txt@"]);
        fixture.svn(&["copy", "same.txt", "copied.txt"]);
        fs::remove_file(fixture.wc.join("missing.txt")).unwrap();
        fixture
    }

    /// Subversion's settings for one test alone.
    pub fn settings(&self) -> PathBuf {
        let beside = self.temp.path().join("settings");
        fs::create_dir_all(&beside).unwrap();
        beside.join("Subversion")
    }

    /// Puts the repository on a server that wants a sign-in, for reading too unless
    /// `anyone` is `read`, and lets the working copy use it.
    pub fn protect(&self, anyone: &str) -> server::Server {
        let conf = self.repository().join("conf");
        let general = format!(
            "[general]\nanon-access = {anyone}\nauth-access = write\npassword-db = passwd\n\
             authz-db = authz\nrealm = Test realm\n"
        );
        fs::write(conf.join("svnserve.conf"), general).unwrap();
        let users = [ANA, BEN, CAI].map(|(user, password)| format!("{user} = {password}\n"));
        fs::write(conf.join("passwd"), format!("[users]\n{}", users.concat())).unwrap();
        let anyone = if anyone == "read" { "* = r\n" } else { "" };
        let rights = format!("[/]\nana = rw\ncai = rw\nben = r\n{anyone}");
        fs::write(conf.join("authz"), rights).unwrap();
        let server = server::Server::start(&self.repository());
        // The only place where a password is an argument, and only to prepare the test.
        let url = format!("svn://127.0.0.1:{}", server.port);
        let who = ["--username", ANA.0, "--password", ANA.1, "--no-auth-cache"];
        self.svn(&[&["relocate", &url][..], &who].concat());
        server
    }

    pub fn write(&self, path: &str, text: &str) {
        fs::write(self.wc.join(path), text).unwrap();
    }

    pub fn read(&self, path: &str) -> String {
        fs::read_to_string(self.wc.join(path)).unwrap()
    }

    pub fn repository(&self) -> PathBuf {
        self.temp.path().join("repo")
    }

    pub fn url(&self) -> String {
        format!(
            "file:///{}",
            self.repository().display().to_string().replace('\\', "/")
        )
    }

    /// Commits everything as it is, and updates to the new revision.
    pub fn commit_all(&self) {
        self.svn(&["add", "--force", "."]);
        self.svn(&["commit", "-m", "all"]);
        self.svn(&["update"]);
    }

    /// Someone else commits `text` to `path`.
    pub fn commit_elsewhere(&self, path: &str, text: &str) {
        let other = self.temp.path().join("other");
        self.svn(&["checkout", &self.url(), &other.display().to_string()]);
        fs::write(other.join(path), text).unwrap();
        self.svn(&["commit", "-m", "other", &other.display().to_string()]);
    }

    /// Someone else adds a file.
    pub fn add_elsewhere(&self, path: &str, text: &str) {
        fs::write(self.other().join(path), text).unwrap();
        self.commit_other();
    }

    /// Someone else's working copy, up to date.
    pub fn other(&self) -> PathBuf {
        let other = self.temp.path().join("other");
        self.svn(&["checkout", &self.url(), &other.display().to_string()]);
        other
    }

    /// They commit what they did in it.
    pub fn commit_other(&self) {
        let other = self.temp.path().join("other").display().to_string();
        self.svn(&["add", "--force", &other]);
        self.svn(&["commit", "-m", "other", &other]);
    }

    /// Someone else commits `folders` new folders of 20 files each.
    pub fn commit_many(&self, folders: usize) {
        let seed = self.other().join("seed");
        fs::create_dir(&seed).unwrap();
        for at in 0..20 {
            fs::write(seed.join(format!("{at}.txt")), "text").unwrap();
        }
        self.commit_other();
        let mut command = Command::new(svn_program().with_file_name("svnmucc.exe"));
        command.args(["--non-interactive", "-m", "many", "--root-url", &self.url()]);
        command.arg("--config-dir").arg(&self.config);
        for at in 0..folders {
            command.args(["cp", "HEAD", "seed", &format!("many{at:02}")]);
        }
        run(&mut command);
    }

    /// Adds `count` revisions that each make a folder, with long messages, at once.
    pub fn load_revisions(&self, count: u64) {
        let first = self.youngest() + 1;
        let mut dump = "SVN-fs-dump-format-version: 2\n\n".to_owned();
        for at in first..first + count {
            let message = format!("Revision {at} {}", "of many ".repeat(40));
            let props = format!("K 7\nsvn:log\nV {}\n{message}\nPROPS-END\n", message.len());
            let size = props.len();
            dump += &format!(
                "Revision-number: {at}\nProp-content-length: {size}\nContent-length: {size}\n\n\
                 {props}\nNode-path: folder-{at}\nNode-kind: dir\nNode-action: add\n\n\n"
            );
        }
        let file = self.temp.path().join("dump");
        fs::write(&file, dump).unwrap();
        run(Command::new(svn_program().with_file_name("svnadmin.exe"))
            .args(["load", "--quiet", "--no-flush-to-disk"])
            .arg(self.repository())
            .stdin(fs::File::open(&file).unwrap()));
    }

    /// Another program updates the working copy, and is held up on the way.
    pub fn update_halfway(&self) -> Halfway {
        self.commit_many(60);
        let server = server::Server::start(&self.repository());
        let relay = server::Relay::to(&server);
        self.svn(&["relocate", &format!("svn://127.0.0.1:{}/", relay.port)]);
        relay.hold();
        let update = Command::new(svn_program())
            .args(["update", "--non-interactive", "--config-dir"])
            .arg(&self.config)
            .current_dir(&self.wc)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let first = self.wc.join("many00").join("0.txt");
        for _ in 0..400 {
            if first.exists() {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        assert!(first.exists(), "the update didn't begin");
        // It takes what the relay lets pass, and then waits. Ended before that, it could
        // leave a file that Subversion has not recorded.
        let database = self.wc.join(".svn");
        let size = || {
            let files = ["wc.db", "wc.db-journal", "wc.db-wal"];
            files.map(|name| {
                let about = fs::metadata(database.join(name)).ok()?;
                Some((about.len(), about.modified().ok()?))
            })
        };
        let (mut last, mut quiet) = (size(), 0);
        for _ in 0..200 {
            thread::sleep(Duration::from_millis(50));
            let now = size();
            quiet = if now == last { quiet + 1 } else { 0 };
            last = now;
            if quiet == 10 {
                break;
            }
        }
        Halfway {
            update,
            relay,
            _server: server,
        }
    }

    /// Someone deletes `path`, and the update that should remove it here can't, because
    /// it is open. The removal then waits for the next cleanup.
    pub fn leave_a_removal(&self, path: &str) {
        let other = self.other();
        self.svn(&["delete", &other.join(path).display().to_string()]);
        self.svn(&["commit", "-m", "gone", &other.display().to_string()]);
        let held = {
            use std::os::windows::fs::OpenOptionsExt;
            let mut options = fs::OpenOptions::new();
            options.read(true).share_mode(1);
            options.open(self.wc.join(path)).unwrap()
        };
        let output = Command::new(svn_program())
            .args(["update", "--non-interactive", "--config-dir"])
            .arg(&self.config)
            .current_dir(&self.wc)
            .output()
            .unwrap();
        assert!(!output.status.success(), "nothing was in the way");
        drop(held);
    }

    /// Makes `script` (a batch file) the repository's `name` hook.
    pub fn hook(&self, name: &str, script: &str) {
        let hook = self.repository().join("hooks").join(format!("{name}.bat"));
        fs::write(hook, script.replace('\n', "\r\n")).unwrap();
    }

    pub fn unhook(&self, name: &str) {
        fs::remove_file(self.repository().join("hooks").join(format!("{name}.bat"))).unwrap();
    }

    /// The newest revision.
    pub fn youngest(&self) -> u64 {
        let look = svn_program().with_file_name("svnlook.exe");
        let output = run(Command::new(look).arg("youngest").arg(self.repository()));
        output.trim().parse().unwrap()
    }

    /// The message of the newest revision.
    pub fn message(&self) -> String {
        // `svnlook` writes the console's encoding, and XML is always UTF-8.
        let xml = self.svn(&["log", "--xml", "-r", "HEAD", &self.url()]);
        let (_, rest) = xml.split_once("<msg>").unwrap();
        rest.split_once("</msg>").unwrap().0.replace("\r\n", "\n")
    }

    /// What the newest revision changed, as `M /path`, sorted.
    pub fn changed(&self) -> Vec<String> {
        let xml = self.svn(&["log", "--xml", "-v", "-r", "HEAD", &self.url()]);
        let mut found: Vec<_> = xml
            .split("<path")
            .skip(1)
            .filter(|part| !part.starts_with('s'))
            .map(|part| {
                let action = part.split_once("action=\"").unwrap().1;
                let path = part.split_once('>').unwrap().1;
                format!("{} {}", &action[..1], path.split_once('<').unwrap().0)
            })
            .collect();
        found.sort();
        found
    }

    pub fn svn(&self, args: &[&str]) -> String {
        let folder: &Path = if self.wc.is_dir() {
            &self.wc
        } else {
            self.wc.parent().unwrap()
        };
        run(Command::new(svn_program())
            .args(args)
            .args(["--non-interactive", "--config-dir"])
            .arg(&self.config)
            .current_dir(folder))
    }
}

fn run(command: &mut Command) -> String {
    let output = command
        .output()
        .unwrap_or_else(|e| panic!("{command:?}: {e}. Set ULTRA_SVN to the path of svn.exe."));
    assert!(
        output.status.success(),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}
