# Using Ultra SVN

How each part works, and what it does to keep your work safe.

- [Commit](#commit)
- [Update](#update)
- [Log](#log)
- [Revert](#revert)
- [Resolve conflicts](#resolve-conflicts)
- [Clean up](#clean-up)
- [Ignore](#ignore)
- [Lock and unlock](#lock-and-unlock)
- [Sign in](#sign-in)
- [File names](#file-names)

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

![The log in Ultra SVN: revisions at the left with their files below them, and the message and diff beside them](log.png)

**Log** lists the revisions of the whole working copy, the newest first. Pick one to see its files and its message, and a file to see its diff. It only reads.

- For one file or folder, use the picker above the list. **Log of this file** beside a diff does the same. In a narrow window it is only **Log**, or in the **⋯** menu.
- It loads 200 revisions at a time. **Load 200 more** goes on from there, and **Stop** keeps what has arrived.
- A renamed or copied file keeps its history under the old names, and its diff compares it with what it was made from.
- An item that is gone from the newest revision shows its history up to the revision you have.
- Binary files and files over 8 MB have no diff.
- Ultra SVN asks the server when you open **Log**, load more, pick a revision or a file, or press **Refresh** after that. Nothing is kept on disk, so it needs the server each time.

## Revert

![After reverting two lines in Ultra SVN: a strip above the diff offers Undo](revert.png)

**Revert file** takes a change back whole, **Revert** beside a block only that block. For single lines, press or drag over their line numbers, then press **Revert 2 lines**. Ultra SVN asks no questions first, because **Undo** or Ctrl+Z brings everything back.

- Changed lines go back, added lines go away, and deleted lines return. The rest of the file keeps every byte.
- An added file stays on disk, unversioned. A moved item goes back with both its halves, and a folder with everything in it. The button says how many changes that is.
- Binary, added, deleted, missing and replaced files go back only whole. Conflicts have to be resolved first.
- If the file changed since it was shown, or another program has it open, Ultra SVN reverts nothing and says so.
- Ultra SVN refuses what Undo couldn't bring back. That is a copied or moved folder with unversioned or ignored files in it, a replaced folder, and some properties with characters outside the Windows code page.
- The version from before is kept for 30 days in `%LOCALAPPDATA%\app.ultra.svn\kept`. **Show it** opens the folder.
- Undo works for every revert since you opened the folder, the newest first, until Ultra SVN closes. It doesn't bring back change lists. If the file changed after the revert, Undo writes nothing, and you can copy from the kept version.

## Resolve conflicts

![Resolving a conflict in Ultra SVN: both versions beside each other, and the result below them](conflict.png)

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

![Taking over a lock in Ultra SVN: the dialog names who has it, since when and why, and Cancel is the default](locks.png)

Use the **⋯** menu beside a diff for one file, or **More** > **Locks…** for several. A message is optional.

- Files you have locked are marked **locked** in **Changes**. For a file of someone else, their name shows after Ultra SVN asked the server, and **Locks…** says since when and why.
- **Locks…** also lists the files with `svn:needs-lock`. They are read-only until you lock them.
- A commit gives your locks back. Tick **Keep my lock** to keep them.
- If someone else has the lock, Ultra SVN says who. **Take over…** and **Break…** name that person and ask first.
- If your lock was taken or broken, the next update or a refused commit says so. A lock that was only broken doesn't stop a commit, because Subversion allows it.

## Sign in

![Signing in to a server in Ultra SVN, with Remember me ticked](sign-in.png)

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
