//! Asking a server who it is: the realm of its sign-in, and its certificate. `svn` tells
//! neither without its interactive mode.
//!
//! Nothing here decides anything. The realm is only shown, and `svn` compares the
//! certificate with the one it gets itself.

use std::{
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    time::Duration,
};

/// How long a server may take for each step.
const PATIENCE: Duration = Duration::from_secs(5);
/// The longest greeting that is read.
const MAX_GREETING: usize = 16 * 1024;
/// The longest text of a certificate or a realm that is shown.
const MAX_TEXT: usize = 200;

/// The server part of a repository's URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// `svn`, `http` or `https`.
    pub scheme: String,
    /// As in the URL, so an IPv6 address has its brackets.
    pub host: String,
    pub port: u16,
    /// What comes after it, with the `/` at its start.
    path: String,
    /// The user named in the URL.
    pub user: Option<String>,
}

/// A certificate that a server showed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Certificate {
    pub subject: String,
    pub issuer: String,
    /// The host names it is for.
    pub hosts: Vec<String>,
    /// Dates as Subversion writes them.
    pub from: String,
    pub until: String,
    pub sha1: String,
    pub sha256: String,
    /// All of it, in base64.
    pub(super) encoded: String,
}

impl Server {
    /// The server of a URL that Ultra SVN can sign in to. A tunnel, such as `svn+ssh`,
    /// signs in by itself, and a local repository has no server.
    pub fn of(url: &str) -> Option<Server> {
        let (scheme, rest) = url.split_once("://")?;
        let usual = usual_port(scheme)?;
        let end = rest.find('/').unwrap_or(rest.len());
        let (place, path) = rest.split_at(end);
        let (user, place) = match place.rsplit_once('@') {
            Some((user, place)) => (Some(user), place),
            None => (None, place),
        };
        let (host, port) = match place.rsplit_once(':') {
            Some((host, port)) if !port.ends_with(']') => (host, port.parse().ok()?),
            _ => (place, usual),
        };
        // A user may stand before a password, which is not for Ultra SVN.
        let user = user.map(|u| u.split(':').next().unwrap_or(u).to_owned());
        Some(Server {
            scheme: scheme.to_owned(),
            host: host.to_ascii_lowercase(),
            port,
            path: if path.is_empty() { "/" } else { path }.to_owned(),
            user: user.filter(|user| !user.is_empty()),
        })
        .filter(|server| !server.host.is_empty())
    }

    /// How Subversion names it: always with its port.
    pub fn key(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }

    /// How a user knows it: with its port only if that is unusual.
    pub fn title(&self) -> String {
        if usual_port(&self.scheme) == Some(self.port) {
            format!("{}://{}", self.scheme, self.host)
        } else {
            self.key()
        }
    }

    fn bare_host(&self) -> &str {
        self.host.trim_start_matches('[').trim_end_matches(']')
    }
}

fn usual_port(scheme: &str) -> Option<u16> {
    match scheme {
        "svn" => Some(3690),
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    }
}

/// The realm `server` asks a sign-in for, if it says so. `known` is a certificate that the
/// user trusts although Windows may not.
pub fn realm(server: &Server, known: Option<&str>) -> Option<String> {
    let found = match server.scheme.as_str() {
        "svn" => greeting(server),
        _ => {
            let answer = system::ask(server, &server.path, known.is_some())?;
            // Another server's words are not shown as this one's.
            if known.is_some_and(|known| answer.certificate.is_none_or(|c| c.encoded != known)) {
                return None;
            }
            from_header(&answer.sign_in?)
        }
    };
    found.map(|realm| clean(&realm))
}

/// The certificate of `server`, whether it is valid or not. Only the host learns that it
/// was asked: the address of the repository is not sent.
pub fn certificate(server: &Server) -> Option<Certificate> {
    system::ask(server, "/", true)?.certificate
}

/// What an HTTP server answered.
struct Answer {
    certificate: Option<Certificate>,
    /// The header that asks for a sign-in.
    sign_in: Option<String>,
}

/// The realm in a header such as `Basic realm="Projects"`.
fn from_header(header: &str) -> Option<String> {
    let at = header.to_ascii_lowercase().find("realm=\"")? + "realm=\"".len();
    let mut realm = String::new();
    let mut letters = header.get(at..)?.chars();
    loop {
        match letters.next()? {
            '"' => return Some(realm),
            '\\' => realm.push(letters.next()?),
            letter => realm.push(letter),
        }
    }
}

/// Begins to talk with `svnserve`, up to where it asks for a sign-in.
fn greeting(server: &Server) -> Option<String> {
    let mut places = (server.bare_host(), server.port).to_socket_addrs().ok()?;
    let mut stream = places.find_map(|at| TcpStream::connect_timeout(&at, PATIENCE).ok())?;
    stream.set_read_timeout(Some(PATIENCE)).ok()?;
    stream.set_write_timeout(Some(PATIENCE)).ok()?;
    list(&mut stream)?;
    let url = format!("svn://{}:{}{}", server.host, server.port, server.path);
    let hello = format!(
        "( 2 ( edit-pipeline svndiff1 absent-entries depth ) {}:{url} ) ",
        url.len()
    );
    stream.write_all(hello.as_bytes()).ok()?;
    let asked = list(&mut stream)?;
    asked.starts_with("( success").then(|| last_text(&asked))?
}

/// Reads one list, `( … )`, with what is in it.
fn list(stream: &mut impl Read) -> Option<String> {
    let mut read = Vec::new();
    let mut depth = 0;
    let mut byte = [0];
    let mut number = 0usize;
    loop {
        stream.read_exact(&mut byte).ok()?;
        if read.is_empty() && byte[0].is_ascii_whitespace() {
            // The end of the list before.
            continue;
        }
        read.push(byte[0]);
        match byte[0] {
            b'(' => depth += 1,
            b')' => depth -= 1,
            digit @ b'0'..=b'9' => {
                number = number
                    .saturating_mul(10)
                    .saturating_add((digit - b'0').into());
                continue;
            }
            // A text of that many bytes, which can hold brackets of its own.
            b':' if number <= MAX_GREETING => {
                let mut text = vec![0; number];
                stream.read_exact(&mut text).ok()?;
                read.extend(text);
            }
            _ => {}
        }
        number = 0;
        if read.len() > MAX_GREETING {
            return None;
        }
        if depth == 0 && byte[0] == b')' {
            return String::from_utf8(read).ok();
        }
    }
}

/// The last text of a list, such as `Projects` in `( success ( ( CRAM-MD5 ) 8:Projects ) )`.
fn last_text(list: &str) -> Option<String> {
    let mut found = None;
    let mut rest = list;
    while let Some(at) = rest.find(':') {
        let digits = rest[..at]
            .rfind(|c: char| !c.is_ascii_digit())
            .map_or(0, |end| end + 1);
        let length: usize = rest[digits..at].parse().ok()?;
        found = Some(rest.get(at + 1..at + 1 + length)?.to_owned());
        rest = &rest[at + 1 + length..];
    }
    found.filter(|text| !text.is_empty())
}

/// Text from a stranger, made fit for one line: nothing in it can move other words.
fn clean(text: &str) -> String {
    let turns = |c: &char| matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    let mut clean: String = text
        .chars()
        .filter(|c| !c.is_control() && !turns(c))
        .take(MAX_TEXT + 1)
        .collect();
    if clean.chars().count() > MAX_TEXT {
        clean.pop();
        clean.push('…');
    }
    clean
}

#[cfg(windows)]
mod system {
    use std::{ffi::c_void, ptr::null, ptr::null_mut};

    use windows_sys::Win32::{
        Foundation::{FILETIME, SYSTEMTIME},
        Networking::WinHttp::*,
        Security::Cryptography::{
            CERT_CONTEXT, CERT_NAME_DNS_TYPE, CERT_NAME_SEARCH_ALL_NAMES_FLAG,
            CERT_NAME_STR_REVERSE_FLAG, CERT_X500_NAME_STR, CRYPT_INTEGER_BLOB,
            CertFreeCertificateContext, CertGetNameStringW, CertNameToStrW, X509_ASN_ENCODING,
        },
        System::Time::FileTimeToSystemTime,
    };

    use super::{Answer, Certificate, PATIENCE, Server, clean};
    use crate::svn::store::{Kind, base64, hash, hex};

    /// A handle of WinHTTP, closed when it is dropped.
    struct Handle(*mut c_void);

    impl Handle {
        fn new(handle: *mut c_void) -> Option<Handle> {
            (!handle.is_null()).then_some(Handle(handle))
        }

        fn set(&self, option: u32, value: u32) -> Option<()> {
            // SAFETY: the handle is open, and `value` has the length that is passed.
            let done = unsafe {
                WinHttpSetOption(
                    self.0,
                    option,
                    (&raw const value).cast(),
                    size_of::<u32>() as u32,
                )
            };
            (done != 0).then_some(())
        }
    }

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: it is open, and nobody has it after this.
            unsafe { WinHttpCloseHandle(self.0) };
        }
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    /// Sends a request without any sign-in. `any` takes a certificate that can't be
    /// verified.
    pub fn ask(server: &Server, path: &str, any: bool) -> Option<Answer> {
        let is_secure = server.scheme == "https";
        let (agent, host) = (wide("Ultra SVN"), wide(&server.host));
        let (verb, path) = (wide("OPTIONS"), wide(path));
        let wait = i32::try_from(PATIENCE.as_millis()).ok()?;
        // SAFETY: each text ends with a NUL and lives through the call, a null stands for
        // what is left out, and each handle is checked before it is used.
        let (_session, _connection, request) = unsafe {
            // Like `svn`, which knows nothing of Windows' proxy.
            let session = Handle::new(WinHttpOpen(
                agent.as_ptr(),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                null(),
                null(),
                0,
            ))?;
            WinHttpSetTimeouts(session.0, wait, wait, wait, wait);
            let connection = Handle::new(WinHttpConnect(session.0, host.as_ptr(), server.port, 0))?;
            let request = Handle::new(WinHttpOpenRequest(
                connection.0,
                verb.as_ptr(),
                path.as_ptr(),
                null(),
                null(),
                null(),
                if is_secure { WINHTTP_FLAG_SECURE } else { 0 },
            ))?;
            (session, connection, request)
        };
        // Nothing about the user goes out, not even Windows' own sign-in.
        request.set(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_AUTHENTICATION,
        )?;
        request.set(
            WINHTTP_OPTION_AUTOLOGON_POLICY,
            WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH,
        )?;
        if is_secure {
            // SAFETY: a null of no length says that there is no certificate of the user.
            unsafe { WinHttpSetOption(request.0, WINHTTP_OPTION_CLIENT_CERT_CONTEXT, null(), 0) };
            if any {
                request.set(
                    WINHTTP_OPTION_SECURITY_FLAGS,
                    SECURITY_FLAG_IGNORE_UNKNOWN_CA
                        | SECURITY_FLAG_IGNORE_CERT_DATE_INVALID
                        | SECURITY_FLAG_IGNORE_CERT_CN_INVALID
                        | SECURITY_FLAG_IGNORE_CERT_WRONG_USAGE,
                )?;
            }
        }
        // SAFETY: the handle is open, and there is nothing to send besides the request.
        if unsafe { WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) } == 0 {
            return None;
        }
        let certificate = is_secure.then(|| certificate(&request)).flatten();
        // SAFETY: the handle is open, and the second value has to be null.
        let answered = unsafe { WinHttpReceiveResponse(request.0, null_mut()) } != 0;
        Some(Answer {
            certificate,
            sign_in: answered.then(|| sign_in(&request)).flatten(),
        })
    }

    /// The first header that has a realm.
    fn sign_in(request: &Handle) -> Option<String> {
        let mut index = 0;
        loop {
            let mut buffer = [0u16; 2048];
            let mut size = size_of_val(&buffer) as u32;
            // SAFETY: `buffer` has `size` bytes, and `index` counts the headers.
            let found = unsafe {
                WinHttpQueryHeaders(
                    request.0,
                    WINHTTP_QUERY_WWW_AUTHENTICATE,
                    null(),
                    buffer.as_mut_ptr().cast(),
                    &mut size,
                    &mut index,
                )
            };
            if found == 0 {
                return None;
            }
            let header = String::from_utf16_lossy(&buffer[..size as usize / 2]);
            if header.to_ascii_lowercase().contains("realm=") {
                return Some(header);
            }
        }
    }

    fn certificate(request: &Handle) -> Option<Certificate> {
        let mut context: *mut CERT_CONTEXT = null_mut();
        let mut size = size_of_val(&context) as u32;
        // SAFETY: the option gives a pointer, for which there is room.
        let found = unsafe {
            WinHttpQueryOption(
                request.0,
                WINHTTP_OPTION_SERVER_CERT_CONTEXT,
                (&raw mut context).cast(),
                &mut size,
            )
        };
        if found == 0 || context.is_null() {
            return None;
        }
        // SAFETY: Windows gave a whole certificate, which is freed only after it was read.
        unsafe {
            let read = read(&*context);
            CertFreeCertificateContext(context);
            read
        }
    }

    /// # Safety
    ///
    /// `context` has to be one that Windows made.
    unsafe fn read(context: &CERT_CONTEXT) -> Option<Certificate> {
        // SAFETY: the pointers in a certificate's context are valid as long as it is.
        let (bytes, info) = unsafe {
            (
                std::slice::from_raw_parts(context.pbCertEncoded, context.cbCertEncoded as usize),
                &*context.pCertInfo,
            )
        };
        // The name itself comes first, before the country and the like.
        let kind = CERT_X500_NAME_STR | CERT_NAME_STR_REVERSE_FLAG;
        let name = |name: &CRYPT_INTEGER_BLOB| {
            // SAFETY: a null of no length asks for the size, and then `out` has it.
            let written = |out: *mut u16, size: u32| unsafe {
                CertNameToStrW(X509_ASN_ENCODING, name, kind, out, size)
            };
            text(written).first().map(|name| clean(name))
        };
        let hosts = |out: *mut u16, size: u32| {
            // SAFETY: as above.
            unsafe {
                CertGetNameStringW(
                    context,
                    CERT_NAME_DNS_TYPE,
                    CERT_NAME_SEARCH_ALL_NAMES_FLAG,
                    null(),
                    out,
                    size,
                )
            }
        };
        Some(Certificate {
            subject: name(&info.Subject).unwrap_or_default(),
            issuer: name(&info.Issuer).unwrap_or_default(),
            hosts: text(hosts).iter().map(|host| clean(host)).collect(),
            from: date(&info.NotBefore)?,
            until: date(&info.NotAfter)?,
            sha1: hex(&hash(Kind::Sha1, bytes)?),
            sha256: hex(&hash(Kind::Sha256, bytes)?),
            encoded: base64(bytes),
        })
    }

    /// The texts that `write` gives, which are parted by NULs.
    fn text(write: impl Fn(*mut u16, u32) -> u32) -> Vec<String> {
        let size = write(null_mut(), 0);
        let mut buffer = vec![0; size as usize];
        let length = write(buffer.as_mut_ptr(), size).min(size);
        buffer[..length as usize]
            .split(|unit| *unit == 0)
            .filter(|part| !part.is_empty())
            .map(String::from_utf16_lossy)
            .collect()
    }

    fn date(at: &FILETIME) -> Option<String> {
        // SAFETY: a `SYSTEMTIME` is only numbers, for which zero is a value.
        let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
        // SAFETY: both pointers are to values that live through the call.
        (unsafe { FileTimeToSystemTime(at, &mut time) } != 0).then(|| {
            format!(
                "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
                time.wYear, time.wMonth, time.wDay, time.wHour, time.wMinute, time.wSecond
            )
        })
    }
}

#[cfg(not(windows))]
mod system {
    pub fn ask(_: &super::Server, _: &str, _: bool) -> Option<super::Answer> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_name_their_server() {
        let of = |url: &str| Server::of(url).map(|s| (s.key(), s.title(), s.path, s.user));
        let found = |key: &str, title: &str, path: &str, user: Option<&str>| {
            Some((key.into(), title.into(), path.into(), user.map(Into::into)))
        };
        assert_eq!(
            of("https://SVN.example.com/repo/a"),
            found(
                "https://svn.example.com:443",
                "https://svn.example.com",
                "/repo/a",
                None
            )
        );
        assert_eq!(
            of("svn://ana:x@localhost:4000"),
            found(
                "svn://localhost:4000",
                "svn://localhost:4000",
                "/",
                Some("ana")
            )
        );
        assert_eq!(
            of("http://[::1]/r"),
            found("http://[::1]:80", "http://[::1]", "/r", None)
        );
        for other in [
            "file:///C:/repo",
            "svn+ssh://host/repo",
            "https://",
            "C:/repo",
        ] {
            assert_eq!(of(other), None, "{other}");
        }
    }

    #[test]
    fn realms_are_read() {
        let asked = " ( success ( ( ANONYMOUS CRAM-MD5 ) 9:My (nice) ) ) ( rest";
        let read = list(&mut asked.as_bytes()).unwrap();
        assert_eq!(read, "( success ( ( ANONYMOUS CRAM-MD5 ) 9:My (nice) ) )");
        assert_eq!(last_text(&read).as_deref(), Some("My (nice)"));
        assert_eq!(last_text("( success ( ( ) 0: ) )"), None);
        assert_eq!(list(&mut "( 99:short ) ".as_bytes()), None);

        let header = r#"Digest nonce="a", Realm="The \"best\" one", qop="auth""#;
        assert_eq!(from_header(header).as_deref(), Some(r#"The "best" one"#));
        assert_eq!(from_header("Negotiate"), None);
    }

    #[test]
    fn words_of_a_stranger_stay_on_their_line() {
        assert_eq!(clean("a\nb\u{202e}c"), "abc");
        assert_eq!(clean(&"é".repeat(500)).chars().count(), MAX_TEXT + 1);
    }
}
