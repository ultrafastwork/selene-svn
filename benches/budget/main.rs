//! Measures the performance budget of `ROADMAP.md` on the real app.
//!
//! `cargo bench --bench budget` runs it. After `--`, `--keep` leaves the working
//! copies for the next run, `--tortoise` and `--smart` measure TortoiseSVN and
//! SmartSVN too, and `small`, `sizes` or `changed` runs only that part.

#[cfg(windows)]
mod copies;
#[cfg(windows)]
mod window;

#[cfg(not(windows))]
fn main() {
    eprintln!("The benchmarks drive real windows, on Windows only.");
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    budget::run()
}

#[cfg(windows)]
mod budget {
    use std::{
        env,
        ffi::OsString,
        fs, io,
        path::Path,
        process::Command,
        thread,
        time::{Duration, Instant, SystemTime},
    };

    use ultra_svn::svn::{Cancel, SvnBackend, SvnCli};
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};

    use super::{
        copies::{Copies, SIZES, svn_program},
        window::{App, backspace, click, type_char, wheel},
    };

    const LIMIT: Duration = Duration::from_secs(90);
    const SETTINGS: &str = "settings";
    const LARGEST: &str = "100,000";
    /// The name of the largest working copy once 20,000 files are changed.
    const CHANGED: &str = "100,000, 20,000 changed";

    // Where things are in Ultra SVN's window at its first size.
    const SELECT_ALL: (i32, i32) = (24, 112);
    const FILTER: (i32, i32) = (160, 146);
    const FIRST_BOX: (i32, i32) = (24, 196);
    const FIRST_ROW: (i32, i32) = (200, 196);
    const SECOND_ROW: (i32, i32) = (200, 240);
    const REFRESH: (i32, i32) = (851, 25);
    const LIST: (i32, i32) = (160, 400);
    const DIFF: (i32, i32) = (760, 400);

    pub fn run() -> io::Result<()> {
        let asked = |name: &str| env::args().any(|a| a == name);
        let parts = ["small", "sizes", "changed"];
        let part = |name: &str| asked(name) || !parts.iter().any(|p| asked(p));
        let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ultra-svn-budget");
        let copies = Copies::make(root, asked("--keep"))?;
        fs::create_dir_all(copies.path(SETTINGS))?;
        println!("Power: {}\n", power());
        println!("| Measured | Median | Slowest | Runs |\n|---|---|---|---|");

        if part("small") {
            ultra_small(&copies)?;
            if asked("--tortoise") {
                tortoise_diff(&copies)?;
            }
        }
        if part("sizes") {
            for (name, _) in SIZES {
                subversion(&copies, name, name, 0)?;
                reopen(&copies, name, name)?;
                if asked("--tortoise") {
                    tortoise(&copies, name, name)?;
                }
                if asked("--smart") {
                    smart(&copies, name, name)?;
                }
            }
        }
        if part("changed") {
            let longer = format!("{CHANGED} and longer");
            copies.change(true)?;
            subversion(&copies, LARGEST, &longer, 20_000)?;
            copies.change(false)?;
            subversion(&copies, LARGEST, CHANGED, 20_000)?;
            reopen(&copies, LARGEST, CHANGED)?;
            ultra_large(&copies)?;
            if asked("--tortoise") {
                tortoise(&copies, LARGEST, CHANGED)?;
            }
            if asked("--smart") {
                smart(&copies, LARGEST, CHANGED)?;
            }
        }
        Ok(())
    }
    /// Timings on battery are slower and vary more.
    fn power() -> &'static str {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: plain query.
        unsafe { GetSystemPowerStatus(&mut status) };
        match status.ACLineStatus {
            1 => "mains",
            0 => "BATTERY, so timings are slower than on mains",
            _ => "unknown",
        }
    }

    fn row(what: &str, mut times: Vec<Duration>) {
        times.sort_unstable();
        let show = |time: Duration| format!("{:.0} ms", time.as_secs_f64() * 1000.0);
        let (median, slowest) = (times[times.len() / 2], times[times.len() - 1]);
        println!(
            "| {what} | {} | {} | {} |",
            show(median),
            show(slowest),
            times.len()
        );
    }

    /// Runs `one` once to fill the caches, then `runs` times.
    fn repeat(
        runs: usize,
        mut one: impl FnMut() -> io::Result<Duration>,
    ) -> io::Result<Vec<Duration>> {
        one()?;
        (0..runs).map(|_| one()).collect()
    }

    fn resources(who: &str, app: &App) {
        let memory = app.memory() as f64 / (1024.0 * 1024.0);
        let used = app.processor_use(Duration::from_secs(5));
        println!("| {who}, memory | {memory:.0} MB | | |");
        println!("| {who}, processor when idle | {used:.1}% | | |");
    }

    /// What Subversion itself takes, without a window.
    fn subversion(copies: &Copies, folder: &str, label: &str, changes: usize) -> io::Result<()> {
        let svn = SvnCli::at(svn_program()).map_err(io::Error::other)?;
        let svn = svn.with(Some(copies.path(SETTINGS).join("Subversion")), None);
        let folder = copies.path(folder);
        let check = || {
            let start = Instant::now();
            let found = svn.status(&folder, &Cancel::default());
            let count = found.map_err(io::Error::other)?.len();
            if count != changes {
                return Err(io::Error::other(format!("{label}: {count} changes")));
            }
            Ok(start.elapsed())
        };
        if changes > 0 {
            // Nothing is in the caches yet, and the virus scanner sees the new files.
            row(
                &format!("`svn status`, first time: {label}"),
                vec![check()?],
            );
        }
        row(&format!("`svn status`: {label}"), repeat(3, check)?);
        Ok(())
    }
    /// The app to measure: the one just built, or the one `ULTRA_SVN_EXE` names.
    fn program() -> OsString {
        env::var_os("ULTRA_SVN_EXE").unwrap_or_else(|| env!("CARGO_BIN_EXE_ultra-svn").into())
    }

    /// TortoiseSVN's two windows that list local changes, opened as Explorer does.
    fn tortoise(copies: &Copies, folder: &str, label: &str) -> io::Result<()> {
        for (command, name) in [
            ("repostatus", "check for modifications"),
            ("commit", "commit"),
        ] {
            let open = || tortoise_command(command, &copies.path(folder));
            let what = format!("TortoiseSVN: {name}, {label}");
            row(&what, repeat(3, || open()?.opened(LIMIT))?);
            let app = open()?;
            app.opened(LIMIT)?;
            resources(&what, &app);
        }
        Ok(())
    }

    fn tortoise_command(command: &str, path: &Path) -> io::Result<App> {
        App::start(
            Command::new(r"C:\Program Files\TortoiseSVN\bin\TortoiseProc.exe")
                .arg(format!("/command:{command}"))
                .arg(format!("/path:{}", path.display())),
        )
    }

    /// It opens a program of its own for a diff, TortoiseMerge.
    fn tortoise_diff(copies: &Copies) -> io::Result<()> {
        let file = copies.big().join("big.txt");
        let times = repeat(5, || tortoise_command("diff", &file)?.opened(LIMIT))?;
        row("TortoiseSVN: diff of a 1 MB file", times);
        Ok(())
    }

    /// SmartSVN's main window. `SMARTSVN_SETTINGS` is a copy of a settings folder in
    /// which it was set up, so the user's own stays as it is.
    fn smart(copies: &Copies, folder: &str, label: &str) -> io::Result<()> {
        let settings = env::var("SMARTSVN_SETTINGS")
            .map_err(|_| io::Error::other("SMARTSVN_SETTINGS is not set"))?;
        let open = || {
            App::start(
                Command::new(r"C:\Program Files\SmartSVN\bin\smartsvn.exe")
                    .arg(format!("-J-Dsmartsvn.settings={settings}"))
                    .arg(copies.path(folder)),
            )
        };
        let what = format!("SmartSVN: start and read {label}");
        row(&what, repeat(3, || open()?.opened(LIMIT))?);
        let app = open()?;
        app.opened(LIMIT)?;
        resources(&what, &app);
        Ok(())
    }

    /// Starts the real Ultra SVN with settings of its own, as if `folder` was the last
    /// one opened.
    fn ultra(copies: &Copies, folder: Option<&Path>) -> io::Result<App> {
        let settings = copies.path(SETTINGS).join(ultra_svn::APP_ID);
        if settings.exists() {
            fs::remove_dir_all(&settings)?;
        }
        fs::create_dir_all(&settings)?;
        if let Some(folder) = folder {
            let folder = folder.to_str().ok_or_else(|| io::Error::other("folder"))?;
            fs::write(settings.join("last-folder.txt"), folder)?;
        }
        App::start(
            Command::new(program())
                .env("APPDATA", copies.path(SETTINGS))
                .env("ULTRA_SVN", svn_program())
                .env(
                    "ULTRA_SVN_CONFIG_DIR",
                    copies.path(SETTINGS).join("Subversion"),
                )
                .env("NSH_FPS", "0")
                .env("RUST_LOG", "warn"),
        )
    }

    fn ultra_small(copies: &Copies) -> io::Result<()> {
        let times = repeat(5, || ultra(copies, None)?.opened(LIMIT))?;
        row("Ultra SVN: start", times);
        let times = repeat(5, || ultra(copies, None)?.drawn(LIMIT))?;
        row("Ultra SVN: start, without the animation", times);

        let app = ultra(copies, Some(&copies.big()))?;
        app.opened(LIMIT)?;
        // The 1 MB file is the second row, and the short one the first.
        for (what, first) in [("first time", true), ("again", false)] {
            let mut times = Vec::new();
            for _ in 0..11 {
                if first {
                    // As if Subversion wrote to it, so Ultra SVN has to ask for the text.
                    fs::File::options()
                        .write(true)
                        .open(copies.big().join(".svn").join("wc.db"))?
                        .set_modified(SystemTime::now())?;
                }
                times.push(app.time(LIMIT, |w| click(w, SECOND_ROW))?);
                app.time(LIMIT, |w| click(w, FIRST_ROW))?;
            }
            row(
                &format!("Ultra SVN: diff of a 1 MB file, {what}"),
                times.split_off(1),
            );
        }
        // The short file shows now. Without Refresh, Ultra SVN doesn't see a new text.
        let mut times = Vec::new();
        for at in 0..6 {
            let file = copies.big().join("a.txt");
            times.push(app.time(LIMIT, |w| {
                fs::write(file, format!("saved {at}\n")).expect("the file can be written");
                click(w, REFRESH);
            })?);
        }
        row("Ultra SVN: Refresh after saving a file", times.split_off(1));
        app.time(LIMIT, |w| click(w, SECOND_ROW))?;
        resources("Ultra SVN, 1 MB diff open", &app);
        drop(app);

        let app = frames(copies, &copies.big())?;
        app.time(LIMIT, |w| click(w, SECOND_ROW))?;
        scroll("Ultra SVN: scrolling the 1 MB diff", &app, DIFF)
    }

    fn reopen(copies: &Copies, folder: &str, label: &str) -> io::Result<()> {
        let folder = copies.path(folder);
        let times = repeat(3, || ultra(copies, Some(&folder))?.opened(LIMIT))?;
        row(&format!("Ultra SVN: start and read {label}"), times);
        let app = ultra(copies, Some(&folder))?;
        app.opened(LIMIT)?;
        resources(&format!("Ultra SVN, {label}"), &app);
        Ok(())
    }

    fn ultra_large(copies: &Copies) -> io::Result<()> {
        let folder = copies.path(LARGEST);
        let app = ultra(copies, Some(&folder))?;
        app.opened(LIMIT)?;
        let each = |what: &str, act: &dyn Fn(windows_sys::Win32::Foundation::HWND)| {
            let times = repeat(6, || app.time(LIMIT, act))?;
            row(&format!("Ultra SVN, 20,000 changes: {what}"), times);
            io::Result::Ok(())
        };
        each("tick one", &|w| click(w, FIRST_BOX))?;
        each("select or clear all", &|w| click(w, SELECT_ALL))?;
        // Only the text cursor shows that the filter is ready.
        app.window().inspect(|w| click(*w, FILTER));
        thread::sleep(Duration::from_millis(500));
        let mut types = Vec::new();
        for _ in 0..4 {
            types.push(app.time(LIMIT, |w| type_char(w, '7'))?);
            types.push(app.time(LIMIT, backspace)?);
        }
        row(
            "Ultra SVN, 20,000 changes: type in the filter",
            types.split_off(2),
        );
        drop(app);
        let app = frames(copies, &folder)?;
        scroll("Ultra SVN: scrolling 20,000 changes", &app, LIST)
    }

    /// Ultra SVN with NSH's own frame counter on.
    fn frames(copies: &Copies, folder: &Path) -> io::Result<App> {
        drop(ultra(copies, Some(folder))?);
        let app = App::start(
            Command::new(program())
                .env("APPDATA", copies.path(SETTINGS))
                .env("ULTRA_SVN", svn_program())
                .env(
                    "ULTRA_SVN_CONFIG_DIR",
                    copies.path(SETTINGS).join("Subversion"),
                )
                .env("NSH_FPS", "hidden")
                .env("RUST_LOG", "nsh::fps=info"),
        )?;
        // With the counter on it never looks still, so wait for the end of `svn`.
        let mut alone = Instant::now();
        while alone.elapsed() < Duration::from_secs(2) {
            if app.busy() {
                alone = Instant::now();
            }
            thread::sleep(Duration::from_millis(50));
        }
        Ok(app)
    }

    /// Turns the wheel for five seconds, and prints what the counter says.
    fn scroll(what: &str, app: &App, at: (i32, i32)) -> io::Result<()> {
        let window = app.window().ok_or_else(|| io::Error::other("no window"))?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(5) {
            wheel(window, at, -120);
            thread::sleep(Duration::from_millis(16));
        }
        // The counter looks back over two seconds, so the still time before the
        // scrolling is in its first lines.
        let from = start + Duration::from_millis(2500);
        let (mut slowest, mut longest) = (f64::MAX, 0.0f64);
        for (time, line) in app.lines.lock().unwrap().iter() {
            if *time < from {
                continue;
            }
            // `… fps 60/60 frame … gap 16.67/16.65/18.20/20.38 over …`, where the
            // last number of the gap is the longest.
            let after = |name: &str| line.split_once(name)?.1.split(' ').next();
            let shown = after("] fps ").and_then(|f| f.split('/').next()?.parse().ok());
            let gap = after(" gap ").and_then(|g| g.rsplit('/').next()?.parse().ok());
            if let (Some(shown), Some(gap)) = (shown, gap) {
                slowest = slowest.min(shown);
                longest = longest.max(gap);
            }
        }
        if slowest == f64::MAX {
            return Err(io::Error::other("the frame counter wrote nothing"));
        }
        println!("| {what} | {slowest:.0} frames/s at least | {longest:.0} ms between two | |");
        Ok(())
    }
}
