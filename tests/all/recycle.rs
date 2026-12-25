//! Moving what isn't versioned to the real Recycle Bin. What the tests put there, they
//! take away again.

use std::{
    fs,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::common::{Fixture, client};
use ultra_svn::svn::{Cancel, Loose, Recycled, SvnBackend};

/// What the Recycle Bins of this user hold from `folder`: where it was, and where its
/// content is now. Each item is a file `$I…` that says so, and `$R…` with the content.
pub fn recycled(folder: &Path) -> Vec<(PathBuf, PathBuf)> {
    let drive = folder.components().next().unwrap();
    let bins = PathBuf::from(format!("{}\\$Recycle.Bin", drive.as_os_str().display()));
    let mut found = Vec::new();
    for bin in fs::read_dir(bins).into_iter().flatten().flatten() {
        // Those of others can't be read.
        for entry in fs::read_dir(bin.path()).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("$I") else {
                continue;
            };
            let Ok(about) = fs::read(entry.path()) else {
                continue;
            };
            let wide: Vec<u16> = about
                .get(28..)
                .unwrap_or_default()
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .take_while(|c| *c != 0)
                .collect();
            let was = PathBuf::from(String::from_utf16_lossy(&wide));
            if was.starts_with(folder) {
                found.push((was, bin.path().join(format!("$R{rest}"))));
            }
        }
    }
    found.sort();
    found
}

/// Takes what the test put there out of the Recycle Bin when it ends.
pub struct Tidy(pub PathBuf);

impl Drop for Tidy {
    fn drop(&mut self) {
        for (_, content) in recycled(&self.0) {
            let about = content.to_string_lossy().replace("\\$R", "\\$I");
            if fs::symlink_metadata(&content).is_ok_and(|about| about.is_dir()) {
                let _ = fs::remove_dir_all(&content);
            } else {
                let _ = fs::remove_file(&content);
            }
            let _ = fs::remove_file(about);
        }
    }
}

fn tidy(fixture: &Fixture) -> (Tidy, PathBuf) {
    // The Recycle Bin has the long names.
    let real = fs::canonicalize(&fixture.wc).unwrap();
    let real = PathBuf::from(real.to_string_lossy().trim_start_matches("\\\\?\\"));
    (Tidy(real.clone()), real)
}

fn loose(fixture: &Fixture) -> Vec<Loose> {
    client().loose(&fixture.wc, &Cancel::default()).unwrap()
}

fn recycle(fixture: &Fixture, items: &[Loose]) -> Recycled {
    client().recycle(&fixture.wc, items).unwrap()
}

#[test]
fn unversioned_items_go_to_the_recycle_bin() {
    let fixture = Fixture::empty();
    let (_tidy, real) = tidy(&fixture);
    fixture.write("kept.txt", "kept\n");
    fixture.commit_all();
    fixture.svn(&["propset", "svn:ignore", "ignored.txt", "."]);
    fs::create_dir_all(fixture.wc.join("folder/deep")).unwrap();
    fixture.write("folder/one.txt", "one");
    fixture.write("folder/deep/two.txt", "two!");
    fixture.write("naïve 日本@2.txt", "héllo\n");
    fixture.write("ignored.txt", "ignored");
    fixture.write("read only.txt", "read only");
    let read_only = fixture.wc.join("read only.txt");
    let mut permissions = fs::metadata(&read_only).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&read_only, permissions).unwrap();

    let items = loose(&fixture);
    let shown: Vec<_> = items
        .iter()
        .map(|i| (&*i.path, i.ignored, i.folder, i.files, i.nested))
        .collect();
    assert_eq!(
        shown,
        [
            ("folder", false, true, 2, false),
            ("ignored.txt", true, false, 1, false),
            ("naïve 日本@2.txt", false, false, 1, false),
            ("read only.txt", false, false, 1, false),
        ]
    );
    assert_eq!(items[0].size, 7);

    let picked: Vec<Loose> = items.into_iter().filter(|i| !i.ignored).collect();
    let done = recycle(&fixture, &picked);
    assert_eq!(done.left, []);
    assert_eq!(done.moved.len(), 3);
    assert_eq!(fixture.read("ignored.txt"), "ignored");
    assert_eq!(fixture.read("kept.txt"), "kept\n");
    let found = recycled(&real);
    let was: Vec<_> = found.iter().map(|(was, _)| was.clone()).collect();
    let expected = ["folder", "naïve 日本@2.txt", "read only.txt"];
    assert_eq!(was, expected.map(|name| real.join(name)));
    let read = |at: &Path| fs::read_to_string(at).unwrap();
    assert_eq!(read(&found[0].1.join("deep").join("two.txt")), "two!");
    assert_eq!(read(&found[1].1), "héllo\n");
}

#[test]
fn what_changed_or_is_open_stays() {
    let fixture = Fixture::empty();
    let (_tidy, real) = tidy(&fixture);
    for name in ["added.txt", "changed.txt", "gone.txt", "open.txt"] {
        fixture.write(name, "text");
    }
    let items = loose(&fixture);
    fixture.svn(&["add", "added.txt"]);
    fixture.write("changed.txt", "more text");
    fs::remove_file(fixture.wc.join("gone.txt")).unwrap();
    let mut options = fs::OpenOptions::new();
    let held = options.read(true).share_mode(1);
    let _held = held.open(fixture.wc.join("open.txt")).unwrap();
    let done = recycle(&fixture, &items);
    assert_eq!(done.moved, Vec::<String>::new());
    let left: Vec<_> = done.left.iter().map(|(path, _)| path.as_str()).collect();
    assert_eq!(left, ["added.txt", "changed.txt", "gone.txt", "open.txt"]);
    assert!(done.left.iter().all(|(_, why)| !why.is_empty()));
    assert_eq!(fixture.read("changed.txt"), "more text");
    assert_eq!(fixture.read("open.txt"), "text");
    assert_eq!(recycled(&real), []);
}

#[test]
fn a_working_copy_inside_is_marked() {
    let fixture = Fixture::empty();
    let inner = fixture.wc.join("inner");
    fixture.svn(&["checkout", &fixture.url(), &inner.display().to_string()]);
    let [item] = loose(&fixture).try_into().unwrap();
    assert!(item.nested && item.folder);
}

#[test]
fn a_link_goes_without_what_it_leads_to() {
    let fixture = Fixture::empty();
    let (_tidy, _) = tidy(&fixture);
    let target = tempfile::tempdir().unwrap();
    fs::write(target.path().join("precious.txt"), "precious").unwrap();
    // A junction needs no special rights, unlike a symbolic link.
    let link = fixture.wc.join("link");
    let made = Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(target.path())
        .output()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let items = loose(&fixture);
    assert_eq!((items.len(), items[0].size < 100), (1, true));
    let done = recycle(&fixture, &items);
    let read = fs::read_to_string(target.path().join("precious.txt"));
    assert_eq!(read.unwrap(), "precious");
    // Whichever it is, it was said.
    assert_eq!(done.moved.len() + done.left.len(), 1);
    assert_eq!(link.exists(), done.moved.is_empty(), "{done:?}");
}

#[test]
fn what_is_too_large_is_not_deleted_for_good() {
    let fixture = Fixture::empty();
    let (_tidy, _) = tidy(&fixture);
    let path = fixture.wc.join("huge.bin");
    let file = fs::File::create(&path).unwrap();
    let marked = Command::new("fsutil")
        .args(["sparse", "setflag"])
        .arg(&path)
        .output()
        .unwrap();
    if !marked.status.success() {
        eprintln!("not tested: this disk has no sparse files");
        return;
    }
    // More than any Recycle Bin takes, and no space on the disk.
    file.set_len(12 << 40).unwrap();
    drop(file);
    let done = recycle(&fixture, &loose(&fixture));
    assert_eq!(done.moved, Vec::<String>::new());
    assert!(done.left[0].1.contains("for good"), "{:?}", done.left);
    assert!(path.exists());
}
