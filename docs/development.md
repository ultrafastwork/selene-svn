# Developing Ultra SVN

- [Test](#test)
- [Benchmarks](#benchmarks)
- [Dependencies](#dependencies)
- [Layout](#layout)

## Test

```powershell
cargo test
```

The tests make real repositories, so they need `svn.exe` and Subversion's other programs from the same folder. Some start a server that only this computer can reach. They use Subversion settings of their own, so your saved sign-ins are never touched. To try the app that way, set `ULTRA_SVN_CONFIG_DIR` to an empty folder.

They are all in one program, `tests/all`, because each program would hold its own copy of NSH. Put new tests there too. To run one file of them:

```powershell
cargo test --test all log_ui::
```

The checks on GitHub are turned off, so run these before a push too:

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo audit
```

## Benchmarks

```powershell
cargo bench --bench budget
```

This measures the [performance budget](../ROADMAP.md#performance-budget) on the real app. It makes throwaway working copies of 1,000, 20,000 and 100,000 files in the target folder, opens windows on top of the others, and removes everything at the end. Plug the computer in, and leave it alone while it runs.

Making the working copies takes much longer than measuring. Options go after `--`:

| Option | What it does |
|---|---|
| `--keep` | Keeps the working copies, and uses them again in the next run |
| `small`, `sizes`, `changed` | Runs only that part |
| `--tortoise` | Measures TortoiseSVN too |
| `--smart` | Measures SmartSVN too. `SMARTSVN_SETTINGS` must name a copy of a settings folder in which it was set up |

`ULTRA_SVN_EXE` measures another build of Ultra SVN.

## Dependencies

Dependencies stay on their latest versions and free of known vulnerabilities. Before a release:

```powershell
cargo update
cargo audit
```

Keep `default-features = false` on `nsh-engine` in `Cargo.toml`. Its default features bring in the JavaScript engine, and with it a crate that has a known vulnerability.

## Layout

| Path | What it holds |
|---|---|
| `src/svn/` | The `SvnBackend` trait, and `SvnCli`, which runs `svn` and reads its XML as a stream |
| `src/svn/plan.rs` | What has to be added, deleted and committed for the ticked changes |
| `src/svn/commit.rs` | Committing, and its errors in plain words |
| `src/svn/update.rs` | What an update will bring, updating, and stopping it |
| `src/svn/log.rs` | The revisions of an item, what each changed, and those diffs |
| `src/svn/conflict.rs` | Reading a conflict, and resolving it without losing either version |
| `src/svn/revert.rs` | Reverting items and lines, and undoing that |
| `src/svn/cleanup.rs` | Cleaning up after an interrupted operation |
| `src/svn/in_use.rs` | Whether another program is using a working copy |
| `src/svn/steps.rs` | Which files the interrupted operation still has to change |
| `src/svn/recycle.rs` | Listing unversioned files, and moving them to the Recycle Bin |
| `src/svn/ignore.rs` | The rules for ignored files, and changing them |
| `src/svn/lock.rs` | Locking, unlocking, taking over and breaking locks |
| `src/svn/auth.rs` | Signing in and trusting servers: when to ask, and going on after it |
| `src/svn/store.rs` | Subversion's saved sign-ins and trusted certificates |
| `src/svn/probe.rs` | Reading a server's realm and certificate |
| `src/svn/secret.rs` | A password in memory, cleared after use |
| `src/svn/files.rs` | Keeping and replacing files so that nothing is lost |
| `src/svn/old_texts.rs` | The old texts read last, kept in memory for the next diff |
| `src/svn/stamp.rs` | Whether a working copy changed since it was read |
| `src/svn/names.rs` | File names in a form `svn.exe` can read |
| `src/merge.rs` | The result of a conflict while you choose and type |
| `src/lines.rs` | Which old line stands beside which new one, for reverting single lines |
| `src/when.rs` | Dates in Windows' format and time zone |
| `src/ui/` | The window, the lists of local and incoming changes, the log, the commit panel, the diff, reverting, the conflict view, and the dialogs for signing in, certificates, cleaning up, ignoring, removing and locks |
| `src/recent.rs` | The folder to open at the start, kept in `%APPDATA%\app.ultra.svn` |
| `tests/` | The backend, committing, updating, the log, resolving, reverting, cleaning up, the Recycle Bin, ignoring, locks, signing in, certificates and the UI, all against real working copies |
| `benches/budget/` | The performance budget, measured on real windows |
