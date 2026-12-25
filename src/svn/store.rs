//! Subversion's own settings folder: the sign-ins it saved, the certificates the user
//! trusts, and what its settings allow. Passwords are written and read only by `svn`.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};

use super::secret::wipe;

const SIGN_INS: &str = "svn.simple";
const CERTIFICATES: &str = "svn.ssl.server";
/// What a [`Once`] shares with the user's folder, besides the settings.
const SHARED: [&str; 3] = [SIGN_INS, "svn.username", "svn.ssl.client-passphrase"];
const SETTINGS: [&str; 2] = ["config", "servers"];
/// How a [`Once`] is called, and the file in it that is open while it is in use.
const ONCE: &str = "once-";
const IN_USE: &str = "in-use";

/// The folder where `svn` keeps its settings.
#[derive(Debug, Clone)]
pub struct Store {
    folder: PathBuf,
    /// It is not the one `svn` uses by itself, so `svn` has to be told, and then takes
    /// no settings from anywhere else.
    given: bool,
}

/// A sign-in that Subversion knows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Saved {
    /// Such as `<https://svn.example.com:443> Projects`.
    pub realm: String,
    pub user: String,
    /// Without one, Subversion saved only the name.
    pub has_password: bool,
    path: PathBuf,
}

/// A certificate the user trusts, although it can't be verified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trusted {
    /// The certificate in base64.
    pub certificate: String,
    /// The problems it was accepted with, as Subversion's bits.
    pub problems: u32,
}

/// What the user's settings let Subversion keep.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Allowed {
    pub passwords: bool,
    pub certificates: bool,
    /// Whether a [`Once`] would have all the settings.
    pub once: bool,
}

impl Store {
    /// The folder `given`, or the one of the user.
    pub fn new(given: Option<PathBuf>) -> Option<Store> {
        match given {
            Some(folder) => Some(Store {
                folder: std::path::absolute(&folder).unwrap_or(folder),
                given: true,
            }),
            None => Some(Store {
                folder: system::user_folder()?.join("Subversion"),
                given: false,
            }),
        }
    }

    /// The folder, if `svn` has to be told about it.
    pub fn given(&self) -> Option<&Path> {
        self.given.then_some(self.folder.as_path())
    }

    /// The sign-ins for `server`, such as `https://svn.example.com:443`.
    pub fn sign_ins(&self, server: &str) -> Vec<Saved> {
        let start = format!("<{server}>");
        let Ok(entries) = fs::read_dir(self.folder.join("auth").join(SIGN_INS)) else {
            return Vec::new();
        };
        let read = |path: PathBuf| {
            let mut bytes = fs::read(&path).ok()?;
            let text = |name| Some(String::from_utf8_lossy(field(&bytes, name)?).into_owned());
            let found = text("svn:realmstring").map(|realm| Saved {
                realm,
                user: text("username").unwrap_or_default(),
                has_password: field(&bytes, "password").is_some(),
                path,
            });
            // It holds the password, though encrypted.
            wipe(&mut bytes);
            found.filter(|saved| saved.realm.starts_with(&start))
        };
        entries.flatten().filter_map(|e| read(e.path())).collect()
    }

    /// Takes away the entry of `saved`, which has no password: `svn` would not add one to
    /// it. Gives what [`put_back`] needs.
    pub fn set_aside(&self, saved: &Saved) -> Option<(PathBuf, Vec<u8>)> {
        if saved.has_password {
            return None;
        }
        let bytes = fs::read(&saved.path).ok()?;
        // It may have got one since it was read.
        if field(&bytes, "password").is_some() || fs::remove_file(&saved.path).is_err() {
            return None;
        }
        Some((saved.path.clone(), bytes))
    }

    pub fn trusted(&self, server: &str) -> Option<Trusted> {
        let bytes = fs::read(self.certificate(server)?).ok()?;
        let text = |name| std::str::from_utf8(field(&bytes, name)?).ok();
        (text("svn:realmstring")? == server).then_some(())?;
        Some(Trusted {
            certificate: text("ascii_cert")?.to_owned(),
            problems: text("failures")?.trim().parse().ok()?,
        })
    }

    /// Lets Subversion accept exactly this certificate from `server`, and only while it
    /// has no other problems than those of `trusted`.
    ///
    /// `svn` can only save one in its interactive mode. This is the file it would write.
    pub fn trust(&self, server: &str, trusted: &Trusted) -> io::Result<()> {
        let path = self
            .certificate(server)
            .ok_or_else(|| io::Error::other("no name for the certificate"))?;
        let folder = path.parent().unwrap_or(&self.folder);
        fs::create_dir_all(folder)?;
        let problems = trusted.problems.to_string();
        let mut text = String::new();
        for (name, value) in [
            ("ascii_cert", trusted.certificate.as_str()),
            ("failures", problems.as_str()),
            ("svn:realmstring", server),
        ] {
            text += &format!("K {}\n{name}\nV {}\n{value}\n", name.len(), value.len());
        }
        text += "END\n";
        // Another client never sees half of it.
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(text.as_bytes())?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }

    fn certificate(&self, server: &str) -> Option<PathBuf> {
        let name = hex(&system::hash(system::Kind::Md5, server.as_bytes())?);
        Some(self.folder.join("auth").join(CERTIFICATES).join(name))
    }

    /// What the settings allow. When in doubt it is no: `svn` can still decide it alone.
    pub fn allowed(&self) -> Allowed {
        let shared = (!self.given).then(system::shared_folder).flatten();
        let shared = shared.map(|folder| folder.join("Subversion"));
        let folders = shared.iter().chain([&self.folder]);
        let texts: Vec<String> = folders
            .flat_map(|folder| SETTINGS.map(|name| folder.join(name)))
            .filter_map(|file| fs::read(file).ok())
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
            .collect();
        let mut allowed = allowed(texts.iter().map(String::as_str));
        let registry = !self.given && system::has_registry_settings();
        if registry {
            allowed.certificates = false;
        }
        allowed.once = !registry
            && !shared.is_some_and(|folder| SETTINGS.iter().any(|s| folder.join(s).exists()));
        allowed
    }

    /// The folder beside this one that Ultra SVN keeps its own things in.
    fn beside(&self) -> Option<PathBuf> {
        Some(self.folder.parent()?.join(crate::APP_ID))
    }

    /// Removes what an Ultra SVN that was cut off left behind.
    pub fn clean(&self) {
        let Some(entries) = self.beside().and_then(|f| fs::read_dir(f).ok()) else {
            return;
        };
        for entry in entries.flatten() {
            let ours = entry.file_name().to_string_lossy().starts_with(ONCE);
            // One that is in use can't be removed.
            if ours && fs::remove_file(entry.path().join(IN_USE)).is_ok() {
                remove_once(&entry.path());
            }
        }
    }
}

/// Undoes [`Store::set_aside`], unless there is a new entry.
pub fn put_back((path, bytes): (PathBuf, Vec<u8>)) {
    if let Ok(mut file) = File::create_new(path) {
        let _ = file.write_all(&bytes);
    }
}

/// A settings folder with certificates of its own, which are trusted until this is
/// dropped. Everything else in it is the user's: links to it, never copies.
#[derive(Debug)]
pub struct Once {
    store: Store,
    in_use: Option<File>,
}

impl Once {
    pub fn new(user: &Store) -> io::Result<Once> {
        let beside = user.beside().ok_or(io::ErrorKind::NotFound)?;
        fs::create_dir_all(&beside)?;
        let folder = tempfile::Builder::new()
            .prefix(ONCE)
            .tempdir_in(beside)?
            .keep();
        let in_use = system::only_here(&folder.join(IN_USE))?;
        // From here on, dropping it removes what was made.
        let once = Once {
            store: Store {
                folder: folder.clone(),
                given: true,
            },
            in_use: Some(in_use),
        };
        for name in SETTINGS {
            let theirs = user.folder.join(name);
            if theirs.exists() {
                fs::hard_link(theirs, folder.join(name))?;
            }
        }
        fs::create_dir_all(folder.join("auth").join(CERTIFICATES))?;
        for kind in SHARED {
            let theirs = user.folder.join("auth").join(kind);
            fs::create_dir_all(&theirs)?;
            system::link_folder(&folder.join("auth").join(kind), &theirs)?;
        }
        Ok(once)
    }

    pub fn store(&self) -> &Store {
        &self.store
    }
}

impl Drop for Once {
    fn drop(&mut self) {
        self.in_use = None;
        remove_once(&self.store.folder);
    }
}

/// Removes the links first, and nothing at all if one of them stays: what is behind it
/// is the user's.
fn remove_once(folder: &Path) {
    for kind in SHARED {
        let link = folder.join("auth").join(kind);
        if fs::symlink_metadata(&link).is_ok() && fs::remove_dir(&link).is_err() {
            return;
        }
    }
    if let Err(error) = fs::remove_dir_all(folder) {
        log::warn!("could not remove {}: {error}", folder.display());
    }
}

/// The value of `name` in one of Subversion's files of pairs: `K 4`, the name, `V 5`, the
/// value, and `END`.
fn field<'a>(bytes: &'a [u8], name: &str) -> Option<&'a [u8]> {
    let mut rest = bytes;
    let mut part = |kind: &[u8]| {
        let end = rest.iter().position(|b| *b == b'\n')?;
        let length = std::str::from_utf8(rest[..end].strip_prefix(kind)?).ok()?;
        let length: usize = length.trim().parse().ok()?;
        let from = end + 1;
        let to = from.checked_add(length)?;
        let value = rest.get(from..to)?;
        rest = rest.get(to + 1..)?;
        Some(value)
    };
    loop {
        let key = part(b"K ")?;
        let value = part(b"V ")?;
        if key == name.as_bytes() {
            return Some(value);
        }
    }
}

/// Reads Subversion's `config` and `servers` files, the ones that count more last.
fn allowed<'a>(files: impl Iterator<Item = &'a str>) -> Allowed {
    let (mut everything, mut passwords) = (true, true);
    let (mut certificates, mut plain) = (true, false);
    for file in files {
        let mut section = "";
        for line in file.lines() {
            let line = line.trim_start_matches('\u{feff}');
            // A line that starts with a space goes on with the one before.
            if line.starts_with(['#', ' ', '\t']) {
                continue;
            }
            if let Some(name) = line.trim().strip_prefix('[') {
                section = name.trim_end_matches(']');
                continue;
            }
            let Some((name, value)) = line.split_once(['=', ':']) else {
                continue;
            };
            let value = value.trim().to_ascii_lowercase();
            let is_no = ["no", "false", "off", "0"].contains(&value.as_str());
            // The other sections are for some servers only, which `svn` looks at itself.
            let general = ["auth", "global"].contains(&section);
            match name.trim().to_ascii_lowercase().as_str() {
                "store-auth-creds" => {
                    if general {
                        everything = !is_no;
                    }
                    certificates &= !is_no;
                }
                "store-passwords" if general => passwords = !is_no,
                // Ultra SVN turns this off for all servers, but not for some.
                "store-plaintext-passwords" if !general => plain |= !is_no,
                _ => {}
            }
        }
    }
    Allowed {
        passwords: everything && passwords && !plain,
        certificates: everything && certificates,
        once: true,
    }
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        let at = |i: usize| u32::from(group.get(i).copied().unwrap_or(0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            text.push(if i <= group.len() {
                LETTERS[(bits >> (18 - 6 * i) & 63) as usize].into()
            } else {
                '='
            });
        }
    }
    text
}

pub use system::{Kind, hash};

#[cfg(windows)]
mod system {
    use std::{
        ffi::OsString,
        fs::{self, File, OpenOptions},
        io,
        os::windows::{
            ffi::{OsStrExt, OsStringExt},
            fs::OpenOptionsExt,
            io::AsRawHandle,
        },
        path::{Path, PathBuf},
        ptr::{null, null_mut},
    };

    use windows_sys::Win32::{
        Security::Cryptography::{
            BCRYPT_MD5_ALG_HANDLE, BCRYPT_SHA1_ALG_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptHash,
        },
        Storage::FileSystem::{FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT},
        System::{
            Com::CoTaskMemFree,
            IO::DeviceIoControl,
            Ioctl::FSCTL_SET_REPARSE_POINT,
            Registry::{
                HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, RegCloseKey, RegOpenKeyExW,
            },
            SystemServices::IO_REPARSE_TAG_MOUNT_POINT,
        },
        UI::Shell::{FOLDERID_ProgramData, FOLDERID_RoamingAppData, SHGetKnownFolderPath},
    };

    #[derive(Clone, Copy)]
    pub enum Kind {
        /// Only for the names of Subversion's files.
        Md5,
        Sha1,
        Sha256,
    }

    pub fn hash(kind: Kind, bytes: &[u8]) -> Option<Vec<u8>> {
        let (algorithm, size) = match kind {
            Kind::Md5 => (BCRYPT_MD5_ALG_HANDLE, 16),
            Kind::Sha1 => (BCRYPT_SHA1_ALG_HANDLE, 20),
            Kind::Sha256 => (BCRYPT_SHA256_ALG_HANDLE, 32),
        };
        let mut out = vec![0; size];
        let length = u32::try_from(bytes.len()).ok()?;
        // SAFETY: both buffers have the lengths that are passed, and there is no secret.
        let status = unsafe {
            BCryptHash(
                algorithm,
                null(),
                0,
                bytes.as_ptr(),
                length,
                out.as_mut_ptr(),
                size as u32,
            )
        };
        (status == 0).then_some(out)
    }

    fn known_folder(id: &windows_sys::core::GUID) -> Option<PathBuf> {
        let mut path = null_mut();
        // SAFETY: `path` gets a text that ends with a NUL, or null. It is freed below
        // either way, as it has to be.
        unsafe {
            let result = SHGetKnownFolderPath(id, 0, null_mut(), &mut path);
            let found = (result == 0 && !path.is_null()).then(|| {
                let length = (0..).take_while(|at| *path.add(*at) != 0).count();
                OsString::from_wide(std::slice::from_raw_parts(path, length)).into()
            });
            CoTaskMemFree(path.cast());
            found
        }
    }

    /// `%APPDATA%`, as `svn` finds it.
    pub fn user_folder() -> Option<PathBuf> {
        known_folder(&FOLDERID_RoamingAppData)
    }

    /// `%ProgramData%`.
    pub fn shared_folder() -> Option<PathBuf> {
        known_folder(&FOLDERID_ProgramData)
    }

    /// `svn` also reads settings from there, though hardly anybody has any.
    pub fn has_registry_settings() -> bool {
        let path: Vec<u16> = "Software\\Tigris.org\\Subversion\0"
            .encode_utf16()
            .collect();
        [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].iter().any(|root| {
            let mut key: HKEY = null_mut();
            // SAFETY: `path` ends with a NUL, and a key that was opened is closed.
            unsafe {
                let found = RegOpenKeyExW(*root, path.as_ptr(), 0, KEY_READ, &mut key) == 0;
                if found {
                    RegCloseKey(key);
                }
                found
            }
        })
    }

    /// A new file that nobody else can open or remove until it is closed.
    pub fn only_here(path: &Path) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .share_mode(0)
            .open(path)
    }

    /// Makes the folder `link` lead to `target`. Unlike a symbolic link, this needs no
    /// special rights.
    pub fn link_folder(link: &Path, target: &Path) -> io::Result<()> {
        fs::create_dir(link)?;
        let made = lead(link, target);
        if made.is_err() {
            let _ = fs::remove_dir(link);
        }
        made
    }

    fn lead(link: &Path, target: &Path) -> io::Result<()> {
        let shown: Vec<u16> = target.as_os_str().encode_wide().collect();
        let real: Vec<u16> = r"\??\"
            .encode_utf16()
            .chain(shown.iter().copied())
            .collect();
        // The two texts, each with a NUL, after where they are: bytes from the first one.
        let bytes = |text: &[u16]| u16::try_from(text.len() * 2).map_err(io::Error::other);
        let (real_size, shown_size) = (bytes(&real)?, bytes(&shown)?);
        let mut data: Vec<u8> = Vec::new();
        for number in [0, real_size, real_size + 2, shown_size] {
            data.extend(number.to_le_bytes());
        }
        for text in [&real, &shown] {
            data.extend(text.iter().chain([&0]).flat_map(|unit| unit.to_le_bytes()));
        }
        let mut buffer = IO_REPARSE_TAG_MOUNT_POINT.to_le_bytes().to_vec();
        let size = u16::try_from(data.len()).map_err(io::Error::other)?;
        buffer.extend(size.to_le_bytes());
        buffer.extend([0, 0]);
        buffer.extend(data);

        let folder = OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(link)?;
        let mut returned = 0;
        // SAFETY: the handle is open, and `buffer` has the length that is passed.
        let done = unsafe {
            DeviceIoControl(
                folder.as_raw_handle(),
                FSCTL_SET_REPARSE_POINT,
                buffer.as_ptr().cast(),
                buffer.len() as u32,
                null_mut(),
                0,
                &mut returned,
                null_mut(),
            )
        };
        if done == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod system {
    use std::{fs::File, io, path::Path, path::PathBuf};

    #[derive(Clone, Copy)]
    pub enum Kind {
        Md5,
        Sha1,
        Sha256,
    }

    pub fn hash(_: Kind, _: &[u8]) -> Option<Vec<u8>> {
        None
    }

    pub fn user_folder() -> Option<PathBuf> {
        None
    }

    pub fn shared_folder() -> Option<PathBuf> {
        None
    }

    pub fn has_registry_settings() -> bool {
        false
    }

    pub fn only_here(path: &Path) -> io::Result<File> {
        File::create_new(path)
    }

    pub fn link_folder(link: &Path, target: &Path) -> io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SERVER: &str = "https://localhost:443";

    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::new(Some(temp.path().join("Subversion"))).unwrap();
        fs::create_dir_all(store.folder.join("auth").join(SIGN_INS)).unwrap();
        (temp, store)
    }

    fn save(store: &Store, name: &str, pairs: &[(&str, &str)]) -> PathBuf {
        let mut text = String::new();
        for (key, value) in pairs {
            text += &format!("K {}\n{key}\nV {}\n{value}\n", key.len(), value.len());
        }
        let path = store.folder.join("auth").join(SIGN_INS).join(name);
        fs::write(&path, text + "END\n").unwrap();
        path
    }

    #[test]
    fn hashes_and_base64_are_the_usual_ones() {
        let md5 = hex(&hash(Kind::Md5, b"<svn://127.0.0.1:39111> Lab realm").unwrap());
        // What `svn` called its file.
        assert_eq!(md5, "0dbd2d92a96b153b2c0b34fbb20c3d1b");
        let sha1 = hex(&hash(Kind::Sha1, b"abc").unwrap());
        assert_eq!(sha1, "a9993e364706816aba3e25717850c26c9cd0d89d");
        for (text, expected) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v")] {
            assert_eq!(base64(text.as_bytes()), expected);
        }
    }

    #[test]
    fn sign_ins_are_found_by_server() {
        let (_temp, store) = store();
        let realm = ("svn:realmstring", "<https://localhost:443> Projects");
        save(
            &store,
            "a",
            &[("password", "x\ny"), realm, ("username", "ana")],
        );
        let other = ("svn:realmstring", "<https://localhost:4430> Projects");
        save(&store, "b", &[other, ("username", "ben")]);
        fs::write(store.folder.join("auth").join(SIGN_INS).join("c"), "K 99\n").unwrap();
        let found = store.sign_ins(SERVER);
        assert_eq!(found.len(), 1);
        assert_eq!(
            (found[0].user.as_str(), found[0].has_password),
            ("ana", true)
        );
        assert!(store.set_aside(&found[0]).is_none());
    }

    #[test]
    fn a_name_without_a_password_can_be_set_aside() {
        let (_temp, store) = store();
        let realm = ("svn:realmstring", "<https://localhost:443> Projects");
        let path = save(&store, "a", &[realm, ("username", "ana")]);
        let aside = store.set_aside(&store.sign_ins(SERVER)[0]).unwrap();
        assert!(!path.exists());
        put_back(aside);
        assert_eq!(store.sign_ins(SERVER)[0].user, "ana");
    }

    #[test]
    fn trusted_certificates_are_kept_by_server() {
        let (_temp, store) = store();
        assert_eq!(store.trusted(SERVER), None);
        for problems in [8, 10] {
            let trusted = Trusted {
                certificate: "Zm9v".to_owned(),
                problems,
            };
            store.trust(SERVER, &trusted).unwrap();
            assert_eq!(store.trusted(SERVER), Some(trusted));
        }
        assert_eq!(store.trusted("https://localhost:444"), None);
    }

    #[test]
    fn a_private_folder_leads_to_the_users_and_goes_without_touching_it() {
        let (_temp, store) = store();
        fs::write(store.folder.join("servers"), "[global]\n").unwrap();
        let realm = ("svn:realmstring", "<https://localhost:443> Projects");
        let path = save(&store, "a", &[realm, ("username", "ana")]);
        let trusted = Trusted {
            certificate: "Zm9v".to_owned(),
            problems: 8,
        };

        let once = Once::new(&store).unwrap();
        once.store.trust(SERVER, &trusted).unwrap();
        assert_eq!(once.store.sign_ins(SERVER).len(), 1);
        assert_eq!(store.trusted(SERVER), None);
        assert!(once.store.folder.join("servers").exists());
        // Another Ultra SVN that starts leaves it alone.
        store.clean();
        let folder = once.store.folder.clone();
        assert!(folder.exists());
        drop(once);
        assert!(!folder.exists());
        assert!(path.exists() && store.folder.join("servers").exists());

        // Cut off, it is removed by the next one.
        let mut once = Once::new(&store).unwrap();
        once.in_use = None;
        let folder = once.store.folder.clone();
        std::mem::forget(once);
        store.clean();
        assert!(!folder.exists() && path.exists());
    }

    #[test]
    fn settings_decide_what_is_kept() {
        let read = |text: &str| {
            let allowed = allowed([text].into_iter());
            (allowed.passwords, allowed.certificates)
        };
        assert_eq!(read(""), (true, true));
        assert_eq!(read("[global]\n# store-passwords = no\n"), (true, true));
        assert_eq!(read("[global]\nstore-passwords = No\n"), (false, true));
        assert_eq!(read("[auth]\r\nstore-auth-creds=no\r\n"), (false, false));
        // Only for some servers: `svn` leaves out the password there by itself.
        assert_eq!(read("[work]\nstore-auth-creds = no\n"), (true, false));
        assert_eq!(
            read("[work]\nstore-plaintext-passwords = yes\n"),
            (false, true)
        );
        assert_eq!(
            read("[global]\nstore-plaintext-passwords = yes\n"),
            (true, true)
        );
    }
}
