# Roadmap

**Goal:** make Selene the SVN client that Windows users choose, and have no reason to leave.

TortoiseSVN and SmartSVN are mature, so more features alone won't beat them. Selene wins by doing the daily work clearly better, staying fast on working copies of any size, and then covering everything else people still need.

Mac and Linux are out of scope for now.

## What we are up against

Checked on 24 December 2026, from the vendors' own pages. See [Sources](#sources).

| | TortoiseSVN 1.15 | SmartSVN 14.6 | Where Selene can win |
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

They are already good at several things, and Selene has to match them: rename detection, change lists, externals, issue tracker links, the repository browser and the revision graph.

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

These are targets. Measured so far, on a Ryzen 7 8845HS with small text files and a warm disk cache:

| Measured | Result |
|---|---|
| Selene's memory, 100,000 files with 20,000 changed | 55 MB |
| Selene's processor use when idle | 0% |
| Starting `svn.exe` | about 0.1 s |
| `svn status`, one folder of 100 files | about 0.08 s |
| `svn status`, 100,000 files, nothing changed | about 0.6 s |
| `svn status`, 100,000 files, 20,000 changed | **about 8 s** |

Memory is already good. The weak spot is a full check of a working copy with many changed files, and that time is spent inside Subversion. So Selene has to avoid full checks: remember the last state, and check only the folders that changed. This is why milestone 2 comes so early.

TortoiseSVN and SmartSVN are not measured yet, so we can't claim to be faster.

## Milestones

The order matters: each milestone is useful by itself, and the riskiest questions come early.

### 0. Solid ground

- [x] Put the project under version control
- [ ] Run the tests, clippy and `cargo audit` on every change
- [ ] Benchmarks for the budget above, on generated working copies of 1,000, 20,000 and 100,000 files
- [ ] The same benchmarks for TortoiseSVN and SmartSVN, where they can be measured fairly
- [ ] A settings folder of its own (it is now the shared `%APPDATA%\default`)
- [ ] Remember a folder only after it opened as a working copy

**Done when** every budget has a measured number, and we know where Selene is behind.

### 1. The whole day in one window

- [x] See changes and diffs
- [x] Commit exactly what is ticked
- [ ] Preview what an update will bring, then update everything or one folder
- [ ] Resolve text conflicts: mine, theirs, both, or edit the result in a three-way view
- [ ] Revert a file, a block or a line, with Undo
- [ ] Log of a file, folder or working copy, with the diff of each revision
- [ ] Sign-in and certificate prompts, with passwords kept only by Subversion or Windows
- [ ] Cleanup, ignore, lock and unlock

**Done when** you can work a full week without opening another SVN client.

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

**Done when** each task in TortoiseSVN's daily use guide can be done in Selene, or is listed here as left out on purpose.

### 7. Easy to switch, easy to trust

- [ ] Signed installer and automatic, signed updates
- [ ] Website at `selene-svn.ultrafast.work`
- [ ] Explorer menu on Windows 11 and 10. Icon overlays only if they can be added without slowing Explorer
- [ ] First start: find existing working copies and take over useful TortoiseSVN settings
- [ ] Command line for scripts, build tools and editors
- [ ] Command palette, and every action by keyboard
- [ ] Screen reader and high contrast support, tested
- [ ] Translations
- [ ] Crash reports, only if the user agrees

**Done when** a team can move over in an afternoon. This is version 1.0.

## Decision: keep `svn.exe`, or use Subversion's library?

Selene runs `svn.exe`. This is simple and safe: a crash in Subversion can't take Selene down. It also costs a new process for each action, and brings limits with unusual file names.

The library would save about 0.1 s on each action, but probably not the 8 s of a large check, since the same Subversion code does that work. It is also C code that Selene would have to build, ship and keep free of known vulnerabilities.

**Decide at the end of milestone 2,** from the benchmarks. Stay with `svn.exe` if it meets the budget. The `SvnBackend` trait keeps both possible.

## Rules that don't change

- Never lose work. Anything that can destroy local changes can be undone, or asks first
- Never commit more, or less, than what is shown
- Errors in plain words, with the next step
- Packages on their latest versions, with no known vulnerabilities, and few of them
- Every feature is tested against real repositories, never against a user's
- No tracking

## Left out on purpose

- Git support. Selene does one thing well
- Server administration, beyond creating a local repository
- A built-in code editor
- Mac and Linux, for now

## When can we say it?

Selene has made the others look dated when all four are true:

1. It meets its whole performance budget, and beats both on the same benchmarks
2. People who used TortoiseSVN or SmartSVN for years keep Selene after a month, without going back
3. No common task needs another client
4. It has had no known case of lost work

## Sources

- [TortoiseSVN change log](https://tortoisesvn.net/Changelog.txt) and [manual](https://tortoisesvn.net/docs/release/TortoiseSVN_en/help-onepage.html)
- [SmartSVN features](https://www.smartsvn.com/features/) and [what's new](https://smartsvn.com/whats-new)
- [Subversion 1.15 release notes](https://subversion.apache.org/docs/release-notes/1.15.html)
