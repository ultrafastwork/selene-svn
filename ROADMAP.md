# Roadmap

**Goal:** make Ultra SVN the SVN client that Windows users choose, and have no reason to leave.

TortoiseSVN and SmartSVN are mature, so more features alone won't beat them. Ultra SVN wins by doing the daily work clearly better, staying fast on working copies of any size, and then covering everything else people still need.

Mac and Linux are out of scope for now.

## What we are up against

Checked on 24 December 2026, from the vendors' own pages. See [Sources](#sources).

| | TortoiseSVN 1.15 | SmartSVN 14.6 | Where Ultra SVN can win |
|---|---|---|---|
| Shape | Separate dialogs, opened from Explorer | One main window | One window that is always up to date |
| Commit part of a file | Edit the file to undo the other changes, commit, then it is restored | Not listed as a feature | Tick lines in the diff; the file is never touched |
| Setting work aside | Shelving, marked experimental | Not listed as a feature | Shelves in a documented format that lasts |
| Conflicts | Merge tool, plus a dialog for tree conflicts | Three-way conflict solver | Say what happened in plain words, and preview each choice |
| Undoing mistakes | Revert can use the Recycle Bin | Not checked | One Undo for every local action |
| History | Log cache, offline mode, blame, revision graph | Log, blame, revision graph | Instant search over messages, authors, paths and changed text |
| Incoming changes | Check on demand, and a project monitor | Shown in the main window | The same, plus a warning before you edit a file that changed |
| Latest release | Mostly updated libraries | Mostly macOS support | Regular, visible progress |
| Price | Free | Paid for commercial use | Not decided |

They are already good at several things, and Ultra SVN has to match them: rename detection, change lists, externals, issue tracker links, the repository browser and the revision graph.

## Performance budget

Speed is a feature with a test. Each number is checked by a benchmark, and a change that breaks one does not ship.

| Action | Budget |
|---|---|
| Start to a usable window | 0.3 s |
| Reopen a known working copy, showing the last known state | 0.5 s |
| Show one changed file after it is saved | 0.2 s |
| Tick, filter or select all with 20,000 changes | 50 ms |
| Scrolling, any list or diff | No dropped frames at 60 Hz |
| Open the diff of a 1 MB file | 0.1 s |
| Search 100,000 log entries, once cached | 0.1 s |
| Memory with a small working copy | 60 MB |
| Memory with 100,000 files and 20,000 changes | 100 MB |
| Processor use when nothing changes | 0% |

### Where Ultra SVN is

Measured on 25 December 2026 with `cargo bench --bench budget`, on a Ryzen 7 8845HS with mains power and a 60 Hz screen. Numbers are medians.

| Action | Budget | Measured | |
|---|---|---|---|
| Start to a usable window | 0.3 s | 0.19 to 0.27 s, or 0.44 to 0.50 s with the animation in which Windows opens it | Met |
| Reopen a known working copy, showing the last known state | 0.5 s | Not built yet. A full check takes 0.4 s with 1,000 or 20,000 files, 0.5 s with 100,000, and **3.1 to 3.5 s** with 20,000 of them changed | |
| Show one changed file after it is saved | 0.2 s | Not built yet. Pressing Refresh takes 0.12 s in a small working copy | |
| Tick one, with 20,000 changes | 50 ms | 35 ms, or 53 ms in two of three runs | **At the limit** |
| Select all, with 20,000 changes | 50 ms | 35 to 36 ms | Met |
| Filter, with 20,000 changes | 50 ms | 36 ms, or 51 ms in one of three runs | **At the limit** |
| Scrolling 20,000 changes, and a 1 MB diff | No dropped frames at 60 Hz | 60 frames a second, at most 19 ms between two | Met |
| Open the diff of a 1 MB file | 0.1 s | 0.07 s again, 0.10 to 0.12 s the first time | **At the limit** the first time |
| Search 100,000 log entries, once cached | 0.1 s | Not built yet | |
| Memory with a small working copy | 60 MB | 21 MB, or 46 to 57 MB with a 1 MB diff open | Met |
| The same, with a 1 MB file in conflict open | 60 MB | 55 to 57 MB, or **66 to 69 MB** while its result is edited | **Over** while editing |
| Memory with 100,000 files and 20,000 changes | 100 MB | 28 to 29 MB | Met |
| Processor use when nothing changes | 0% | 0.0% | Met |

How it is measured:

- The real app runs in a real window, and gets clicks, keys and wheel turns. A time ends at the last visible change, to the nearest frame (17 ms).
- Memory is the private working set, the number Task Manager shows. Before, it was 55 MB with 20,000 changes, counted in another way.
- After cleanup, ignoring and locks were added, all of it was measured once more, on a busier computer. Everything stayed within the budget or at the same limits, but opening 20,000 changed files took 4.4 s, because `svn status` alone took 4.2 s then.
- Finding the files with `svn:needs-lock` takes 0.05 s with 20,000 files and 0.13 s with 100,000. It runs beside the list and doesn't hold it up.
- The conflicts were measured by hand, without the benchmark, once or twice each.
- The files are small texts, everything is on a local disk, and the disk cache is warm.
- The 20,000 changed files keep their size, which is the slow case: Subversion has to compare their text. `svn status` then takes 2.2 s, and 1.6 s when the files got longer. These numbers vary with the state of the computer: single checks also took 5 s, and 16 s when nothing was cached. An earlier measurement was 8 s.

### Next to TortoiseSVN and SmartSVN

Measured on 24 December 2026. The same working copies, computer and way of timing, from starting the program to a complete list of local changes. Windows' opening animation is included for all.

| | Ultra SVN | TortoiseSVN 1.15.0, Check for Modifications | TortoiseSVN 1.15.0, Commit | SmartSVN 14.6 |
|---|---|---|---|---|
| 1,000 files | **0.4 s** | 0.8 s | 0.7 s | 3.6 s |
| 20,000 files | **0.4 s** | 0.9 s | 0.8 s | 4.9 s |
| 100,000 files | **0.6 s** | 1.9 s | 1.4 s | 8.0 s, then it works for about 50 s more |
| 100,000 files, 20,000 changed | **3.1 s** | 9.8 s | 12.2 s | 12 s, and 69 s in one of three runs |
| Memory, 1,000 files | 21 MB | **7 MB** | 21 MB | 150 MB |
| Memory, 100,000 files, 20,000 changed | **28 MB** | 210 MB | 227 MB | 540 MB |
| Diff of a 1 MB file | **0.1 s** | 1.9 s, in a new TortoiseMerge window | | Not measured |

What this comparison can't say:

- TortoiseSVN opens a new window for each task, and SmartSVN is meant to stay open all day. Starting matters less for SmartSVN than these numbers suggest.
- SmartSVN also builds a folder tree and loads more than local changes. It was an evaluation copy with its first settings.
- TortoiseSVN's icon overlays and its background cache (`TSVNCache`) are not counted, in time or in memory. Ultra SVN has nothing like them.
- Ticking, filtering, scrolling and SmartSVN's diff were not measured in the other two. Their windows are made of other parts, which can't be driven and timed in the same way.
- Update and log were not measured. Blame and merge can't be compared: Ultra SVN doesn't have them yet.

### Where Ultra SVN is behind

1. **Many changed files.** Opening them takes 3.1 s, six times the budget for reopening. Subversion needs 2.2 s of that. Ultra SVN has to remember the last state and check only the folders that changed, which is milestone 2.
2. **Saved files don't show by themselves.** It takes a press on Refresh, and Refresh checks everything. This is milestone 2 as well.
3. **The diff of a 1 MB file is at its limit,** the first time it opens, because that starts `svn.exe` to get the old text. The last few old texts are kept in memory, so opening it again takes 0.07 s. Loading the next one ahead would help the first time too.
4. **Memory in a small working copy.** TortoiseSVN's Check for Modifications uses a third of Ultra SVN's, although it shows only a list.
5. **Ticking and filtering 20,000 changes** takes two frames of the screen, and sometimes a third, which is just over the budget. The version before the update list did the same.
6. **Editing the result of a 1 MB conflict** takes 6 to 9 MB more than the budget, because it holds the text once more. Such a file opens the editor only when asked. A conflict in a small file takes about 34 MB.

## Milestones

The order matters: each milestone is useful by itself, and the riskiest questions come early.

### 0. Solid ground

- [x] Put the project under version control
- [x] Run the tests, clippy and `cargo audit` on every change (by hand; the workflow on GitHub works, but is turned off)
- [x] Benchmarks for the budget above, on generated working copies of 1,000, 20,000 and 100,000 files
- [x] The same benchmarks for TortoiseSVN and SmartSVN, where they can be measured fairly
- [x] A settings folder of its own, `%APPDATA%\app.ultra.svn`
- [x] Remember a folder only after it opened as a working copy

**Done when** every budget has a measured number or is not built yet, and we know where Ultra SVN is behind.

### 1. The whole day in one window

- [x] See changes and diffs
- [x] Commit exactly what is ticked
- [x] Preview what an update will bring, then update everything or one folder
- [x] Resolve text conflicts: mine, theirs, both, or edit the result in a three-way view
- [x] Revert a file, a block or a line, with Undo
- [x] Log of a file, folder or working copy, with the diff of each revision
- [x] Sign-in and certificate prompts, with passwords kept only by Subversion or Windows
- [x] Cleanup, ignore, lock and unlock

**Done when** you can work a full week without opening another SVN client.

**Checked on 25 December 2026: yes for a week of plain work, no if one of these comes up.** All steps are built, but these still need another client:

- Conflicts in properties, and tree conflicts (a moved or deleted item that someone else changed). An ordinary update can bring one, so this is the biggest gap. Milestone 5 has the preview; a plain way out should come sooner
- The first checkout, and switching or merging branches
- Moving, renaming or copying an item with its history. Ultra SVN commits a move that another program made
- Editing properties, such as setting `svn:needs-lock`. Only the ignore rules can be changed
- Updating externals
- Blame, and undoing a committed revision
- Committing a deleted file whose name has characters outside the Windows code page

Nobody has worked a real week with it yet. That is the test that counts.

### 2. Always fresh

- [ ] Watch the working copy and check only what changed, so Refresh is rarely needed
- [ ] Show the last known state at once on opening, then correct it
- [ ] Incoming changes in the same list, with a mark on files you both changed
- [ ] Several working copies in tabs, with idle ones using almost no memory
- [ ] Quiet notifications for the paths and people you choose

**Done when** the 100,000-file budgets hold and the processor is idle when nothing happens.

### 3. The best commit in any SVN client

- [ ] Commit chosen blocks and lines. The part to commit is built in a private temporary checkout, so your file is never changed
- [ ] Detect renames and moves, and offer to record them
- [ ] Change lists, by drag or by key
- [ ] Warnings before committing: conflict markers, very large files, likely passwords or keys
- [ ] Message help: recent messages, templates, spelling, issue numbers, and the project's `bugtraq:` and `tsvn:` rules
- [ ] Commit several working copies or externals together, one revision for each repository

**Done when** committing three lines out of a file takes under ten seconds and cannot damage it.

### 4. History that answers questions

- [ ] A log cache on disk that fills in the background and works offline
- [ ] Instant search by message, author, path, date and issue
- [ ] Search in changed text: "when did this line disappear?"
- [ ] Blame beside the code, with a step back to the version before each change
- [ ] Undo a committed revision
- [ ] A revision graph that opens quickly and starts with only the branches that matter

**Done when** a search over 100,000 revisions feels instant.

### 5. Branches and conflicts without fear

- [ ] Create, switch and compare branches and tags by name, not by URL
- [ ] Merge preview: the files, the revisions and the conflicts, before anything changes
- [ ] See which revisions are merged and which are waiting, and pick some
- [ ] Tree conflicts told as a story ("Ana renamed this file, and you edited it"), with a preview of every way out
- [ ] Shelves: set work aside, name it, bring it back on another branch
- [ ] One Undo history for update, merge, switch, revert and resolve, as far as local changes go

**Done when** someone new to SVN can solve the common tree conflicts without help.

### 6. Nothing missing

What people still open the old tools for.

- [ ] Checkout, including partial checkouts and Pristines On Demand, which can cut the size on disk by up to half
- [ ] Repository browser: copy, move, delete and create on the server
- [ ] Externals and property editors
- [ ] Import, export, relocate, and create a repository
- [ ] Patches: create, preview and apply
- [ ] Image diff, and external diff and merge tools for everything else, such as Office files
- [ ] Hooks on the user's side, with the same settings TortoiseSVN uses where possible

**Done when** each task in TortoiseSVN's daily use guide can be done in Ultra SVN, or is listed here as left out on purpose.

### 7. Easy to switch, easy to trust

- [ ] Signed installer and automatic, signed updates
- [ ] Website at `ultra-svn.ultrafast.work`
- [ ] Explorer menu on Windows 11 and 10. Icon overlays only if they can be added without slowing Explorer
- [ ] First start: find existing working copies and take over useful TortoiseSVN settings
- [ ] Command line for scripts, build tools and editors
- [ ] Command palette, and every action by keyboard
- [ ] Screen reader and high contrast support, tested
- [ ] Translations
- [ ] Crash reports, only if the user agrees

**Done when** a team can move over in an afternoon. This is version 1.0.

## Decision: keep `svn.exe`, or use Subversion's library?

Ultra SVN runs `svn.exe`. This is simple and safe: a crash in Subversion can't take Ultra SVN down. It also costs a new process for each action, and brings limits with unusual file names.

The library would save about 0.1 s on each action, but probably not the 2 s or more of a large check, since the same Subversion code does that work. It is also C code that Ultra SVN would have to build, ship and keep free of known vulnerabilities.

**Decide at the end of milestone 2,** from the benchmarks. Stay with `svn.exe` if it meets the budget. The `SvnBackend` trait keeps both possible.

## Rules that don't change

- Fast, light on memory and beautiful, all three. None is paid for with another
- Never lose work. Anything that can destroy local changes can be undone, or asks first
- Never commit more, or less, than what is shown
- Errors in plain words, with the next step
- Packages on their latest versions, with no known vulnerabilities, and few of them
- Every feature is tested against real repositories, never against a user's
- No tracking

## Left out on purpose

- Git support. Ultra SVN does one thing well
- Server administration, beyond creating a local repository
- A built-in code editor
- Mac and Linux, for now

## When can we say it?

Ultra SVN has made the others look dated when all four are true:

1. It meets its whole performance budget, and beats both on the same benchmarks
2. People who used TortoiseSVN or SmartSVN for years keep Ultra SVN after a month, without going back
3. No common task needs another client
4. It has had no known case of lost work

## Sources

- [TortoiseSVN change log](https://tortoisesvn.net/Changelog.txt) and [manual](https://tortoisesvn.net/docs/release/TortoiseSVN_en/help-onepage.html)
- [SmartSVN features](https://www.smartsvn.com/features/) and [what's new](https://smartsvn.com/whats-new)
- [Subversion 1.15 release notes](https://subversion.apache.org/docs/release-notes/1.15.html)
