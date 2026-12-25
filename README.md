# Ultra SVN

A fast, native Subversion client for Windows, written in Rust with [NSH](https://nsh.dev). There is no web view and no JavaScript engine.

![A diff in Ultra SVN, with the list of changes beside it](docs/changes.png)

## What it does

- **[Commit](docs/guide.md#commit)** exactly the changes you tick, after seeing their diffs.
- **[Update](docs/guide.md#update)** after seeing what will come, and what will conflict.
- **[Log](docs/guide.md#log)** of the working copy, a folder or a file, with the diff of each revision.
- **[Revert](docs/guide.md#revert)** a file, a block or single lines, with Undo.
- **[Resolve conflicts](docs/guide.md#resolve-conflicts)** in the text: mine, theirs, both, or typed by hand.
- **[Clean up](docs/guide.md#clean-up)** after an interrupted operation, and go on where it stopped.
- **[Ignore](docs/guide.md#ignore)** files, and see which rule hides what.
- **[Lock and unlock](docs/guide.md#lock-and-unlock)** files, and see who has them.
- **[Sign in](docs/guide.md#sign-in)** in the window. Only Subversion saves passwords, encrypted by Windows.

It stays fast and light: with 100,000 files it opens in about half a second and uses about 25 MB of memory. All [measurements](ROADMAP.md#performance-budget), and what is still missing, are in the [roadmap](ROADMAP.md).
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

## More

- [Using Ultra SVN](docs/guide.md): how each part works, and its limits
- [Developing Ultra SVN](docs/development.md): tests, benchmarks, dependencies and where the code is
- [Roadmap](ROADMAP.md): what comes next, and how it compares with other clients

## License

Ultra SVN is [fair source](https://fair.io): it is licensed under the [Functional Source License 1.1, with Apache 2.0 as the future license](LICENSE.md) (FSL-1.1-ALv2). You may use it, at work too, and read, modify and redistribute it for any purpose except a competing commercial product or service. Each release also becomes available under the Apache License 2.0 two years after it is published.
