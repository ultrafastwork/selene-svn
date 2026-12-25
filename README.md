# Ultra SVN

A fast, native Subversion client, written in Rust with [NSH](https://nsh.dev). There is no web view and no JavaScript engine.

It opens a working copy, lists the local changes, shows their diffs and commits the ones you choose. It shows what an update will bring before it updates, and resolves conflicts in the text. It reverts a file, a block or single lines, and can undo that. It shows the log of the working copy, a folder or a file, with the diff of each revision. It cleans up after an interrupted operation, ignores files, and locks and unlocks them. What is still missing is in the [roadmap](ROADMAP.md).

![A diff in Ultra SVN, with the list of changes beside it](docs/changes.png)

![Signing in to a server in Ultra SVN, with Remember me ticked](docs/sign-in.png)

![The log in Ultra SVN: revisions at the left with their files below them, and the message and diff beside them](docs/log.png)

![After reverting two lines in Ultra SVN: a strip above the diff offers Undo](docs/revert.png)

![Resolving a conflict in Ultra SVN: both versions beside each other, and the result below them](docs/conflict.png)

![Taking over a lock in Ultra SVN: the dialog names who has it, since when and why, and Cancel is the default](docs/locks.png)

## Requirements

- Rust 1.100 or later, with the Visual Studio C++ build tools
- The `svn` command-line client, 1.15 or later

TortoiseSVN's installer includes `svn.exe`, but leaves it out by default. Run the installer again, choose **Modify**, and turn on **command line client tools**.

Ultra SVN uses the newest client it finds on `PATH` or in the TortoiseSVN and SlikSVN folders. Set `ULTRA_SVN` to use a specific one. It refuses clients older than 1.15, because signing in is only tested with that version.

## Run

```powershell
cargo run --release
```

Pass a folder to open it directly: `cargo run --release -- D:\work\project`.

## Commit

Tick the changes to commit, write a message, and press **Commit** or Ctrl+Enter.

- Only the ticked changes are committed. A new parent folder or the other half of a move is included when Subversion needs it, and Ultra SVN says so first.
- Ticked unversioned files are added, and ticked missing files are deleted. An unversioned folder is added with everything in it, except ignored files.
- A copied folder is always committed whole, because Subversion can't commit part of a copy.
- Conflicted and obstructed items can't be ticked.
- If a commit fails, the message and the ticks stay. Files it had already added stay added.
- A running commit can't be cancelled, and the window stays open until it ends.

## Update

**Incoming** lists what the server has that your working copy doesn't, with each diff. Opening it changes nothing. Choose the whole working copy or one folder, and press **Update**.

- The update goes to exactly the revision in the list. If the working copy changed since the list was read, Ultra SVN updates nothing and reads a new list.
- Files you changed too are marked **Merges with yours** or **Will conflict**. Ultra SVN checks the first 100 of them, and marks the others **You changed it too**.
- A conflict is left for you, with both versions kept. See [Resolve conflicts](#resolve-conflicts).
- **Stop** ends an update and cleans up after it. What had already arrived stays, and the next update brings the rest.
- Externals are not updated.
- Ultra SVN asks the server only when you open **Incoming**, press **Refresh** after that, or commit or update.

## Log

**Log** lists the revisions of the whole working copy, the newest first. Pick one to see its files and its message, and a file to see its diff. It only reads.

- For one file or folder, use the picker above the list. **Log of this file** beside a diff does the same. In a narrow window it is only **Log**, or in the **⋯** menu.
- It loads 200 revisions at a time. **Load 200 more** goes on from there, and **Stop** keeps what has arrived.
- A renamed or copied file keeps its history under the old names, and its diff compares it with what it was made from.
- An item that is gone from the newest revision shows its history up to the revision you have.
- Binary files and files over 8 MB have no diff.
- Ultra SVN asks the server when you open **Log**, load more, pick a revision or a file, or press **Refresh** after that. Nothing is kept on disk, so it needs the server each time.

## Revert

**Revert file** takes a change back whole, **Revert** beside a block only that block. For single lines, press or drag over their line numbers, then press **Revert 2 lines**. Ultra SVN asks no questions first, because **Undo** or Ctrl+Z brings everything back.

- Changed lines go back, added lines go away, and deleted lines return. The rest of the file keeps every byte.
- An added file stays on disk, unversioned. A moved item goes back with both its halves, and a folder with everything in it. The button says how many changes that is.
- Binary, added, deleted, missing and replaced files go back only whole. Conflicts have to be resolved first.
- If the file changed since it was shown, or another program has it open, Ultra SVN reverts nothing and says so.
- Ultra SVN refuses what Undo couldn't bring back. That is a copied or moved folder with unversioned or ignored files in it, a replaced folder, and some properties with characters outside the Windows code page.
- The version from before is kept for 30 days in `%LOCALAPPDATA%\app.ultra.svn\kept`. **Show it** opens the folder.
- Undo works for every revert since you opened the folder, the newest first, until Ultra SVN closes. It doesn't bring back change lists. If the file changed after the revert, Undo writes nothing, and you can copy from the kept version.

## Resolve conflicts

Pick a file marked **C** in **Changes**. Your version and theirs show beside each other, with what was there before both.

- Under each conflict, take **Mine**, **Theirs**, or both in either order. Everything that merged by itself stays, whatever you take.
- The result is below, and you can type in it. Ctrl+Z also undoes a choice.
- Nothing is written until you press **Mark as resolved**. If the file changed on disk in the meantime, or another program has it open, Ultra SVN writes nothing and says so.
- The file from before and your version are kept for 30 days in `%LOCALAPPDATA%\app.ultra.svn\kept`. **Show them** opens the folder.
- Choices that are not written yet stay while you look at other files. They are lost when Ultra SVN closes, so it asks first.
- For a file that isn't text, such as an image or UTF-16, keep one of the two.
- A file that mixes line ends or isn't UTF-8 can't be typed in here. Choosing works, and keeps every other byte.
- Files over 512 KB show the result only when you press **Edit the result**, and then without colors, to save memory.

Conflicts in properties, and those of moved or deleted items, still need TortoiseSVN or `svn`. Ultra SVN says which kind it is.

## Clean up

When an operation was interrupted, the working copy stays locked. Ultra SVN says so above the list. **Clean up** there, or **More** > **Clean up…**, puts it in order. If a commit, an update, a revert or a resolved conflict met the lock, one button cleans up and goes on with it. Your message, ticks and choices stay.

- Ultra SVN doesn't clean up while another Subversion program has the working copy open, and names that program. If it can't tell, it says why and asks first.
- A cleanup deletes no unversioned files. If finishing the interrupted work overwrites or removes a file, the version from before is kept for 30 days in `%LOCALAPPDATA%\app.ultra.svn\kept`.
- If another program was stopped at a bad moment, one new file can be left that Subversion doesn't know yet. It shows as unversioned, and **Incoming** says that it will conflict. Remove it before you update, as below, if it isn't yours.

**More** > **Remove unversioned files…** shows the exact list first. Ignored files are in it, but not ticked. What you tick goes to the Recycle Bin. What can't go there stays where it is, and Ultra SVN says so.

## Ignore

Pick an unversioned item and press **Ignore…**. You can ignore that item, all files with its extension in the folder, or that extension in the folders below too.

- Each choice shows the rule, and how many items it hides now.
- The rule is a property of the folder (`svn:ignore` or `svn:global-ignores`). It is a local change, so commit it to share it.
- Rules that are there already stay as they are, in the same order. **Undo** or Ctrl+Z takes the new one back.
- **More** > **Ignored files…** lists what is ignored and by which rule. **Stop ignoring** takes the whole rule away.
- A versioned file can't be ignored. The **⋯** menu beside its diff says why.

## Lock and unlock

Use the **⋯** menu beside a diff for one file, or **More** > **Locks…** for several. A message is optional.

- Files you have locked are marked **locked** in **Changes**. For a file of someone else, their name shows after Ultra SVN asked the server, and **Locks…** says since when and why.
- **Locks…** also lists the files with `svn:needs-lock`. They are read-only until you lock them.
- A commit gives your locks back. Tick **Keep my lock** to keep them.
- If someone else has the lock, Ultra SVN says who. **Take over…** and **Break…** name that person and ask first.
- If your lock was taken or broken, the next update or a refused commit says so. A lock that was only broken doesn't stop a commit, because Subversion allows it.

## Sign in

Ultra SVN uses the sign-ins Subversion has saved, also those from TortoiseSVN. When a server wants another one, a dialog asks for it and says which server and realm it is. Then what you were doing goes on, with your message, ticks and choices as they were.

- With **Remember me**, Subversion saves the password, encrypted by Windows. Other Subversion programs use it too. Without it, you stay signed in until Ultra SVN closes.
- Your Subversion settings count. With `store-passwords = no`, for example, **Remember me** is off. Ultra SVN never lets Subversion save a password as plain text.
- **Cancel** or Escape leaves everything as it was.
- If your account isn't allowed to do something, Ultra SVN says so and offers **Sign in as someone else**.
- Several requests that need the same sign-in ask once.
- A commit is sent again after a sign-in only if the server refused it before anything was committed.
- The password goes to `svn` through a pipe. It is never in a command line, an environment variable, a log or a file of Ultra SVN.

If a server's certificate can't be verified, Ultra SVN shows who it is for, who issued it, its dates, its fingerprints and what is wrong with it.

- **Trust once** lasts until Ultra SVN closes. **Always trust** is saved in Subversion's own folder, so other Subversion programs trust it too.
- Both are only for that certificate with those problems. If either changes, Ultra SVN asks again, and warns if you had trusted another certificate before.
## File names

`svn.exe` reads file names in the Windows code page. Ultra SVN works around this for files that exist, but it can't commit a deleted or missing file whose name has characters outside that code page. It says so and changes nothing. Turning on **Use Unicode UTF-8 for worldwide language support** in Windows' region settings should remove the limit.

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

This measures the [performance budget](ROADMAP.md#performance-budget) on the real app. It makes throwaway working copies of 1,000, 20,000 and 100,000 files in the target folder, opens windows on top of the others, and removes everything at the end. Plug the computer in, and leave it alone while it runs.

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

## License

Ultra SVN is [fair source](https://fair.io): it is licensed under the [Functional Source License 1.1, with Apache 2.0 as the future license](LICENSE.md) (FSL-1.1-ALv2). You may use it, at work too, and read, modify and redistribute it for any purpose except a competing commercial product or service. Each release also becomes available under the Apache License 2.0 two years after it is published.
