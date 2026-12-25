//! Enough of a Subversion server over HTTP to be asked for its log, and to refuse it; and
//! the same over HTTPS, with any certificate.

use std::{
    fs,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use tempfile::TempDir;

use super::{ANA, BEN};

/// The message of the only revision.
pub const MESSAGE: &str = "Hello from the web";

/// A repository at `/r`.
pub struct Web {
    pub port: u16,
    /// How many requests it answered.
    pub answered: Arc<AtomicUsize>,
}

impl Web {
    /// With the id of a repository, so its working copies can use it.
    pub fn start(uuid: &str, wants_sign_in: bool) -> Web {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let answered = Arc::new(AtomicUsize::new(0));
        let (count, uuid) = (answered.clone(), uuid.to_owned());
        thread::spawn(move || {
            for client in listener.incoming().flatten() {
                let (count, uuid) = (count.clone(), uuid.clone());
                thread::spawn(move || serve(client, &uuid, wants_sign_in, &count));
            }
        });
        Web { port, answered }
    }

    pub fn url(&self) -> String {
        format!("http://localhost:{}/r", self.port)
    }
}

/// Answers the requests of one connection. `None` is its end.
fn serve(client: TcpStream, uuid: &str, wants_sign_in: bool, count: &AtomicUsize) -> Option<()> {
    let mut to = client.try_clone().ok()?;
    let mut from = BufReader::new(client);
    loop {
        let mut head = Vec::new();
        loop {
            let mut line = String::new();
            if from.read_line(&mut line).ok()? == 0 {
                return None;
            }
            if line.trim().is_empty() {
                break;
            }
            head.push(line.trim().to_owned());
        }
        let header = |name: &str| {
            head.iter().find_map(|line| {
                let (found, value) = line.split_once(':')?;
                found.eq_ignore_ascii_case(name).then(|| value.trim())
            })
        };
        let body = body(
            &mut from,
            header("content-length"),
            header("transfer-encoding"),
        )?;
        let who = |(user, password): (&str, &str)| {
            let expected = base64(format!("{user}:{password}").as_bytes());
            header("authorization") == Some(&format!("Basic {expected}"))
        };
        let (status, more, answer) = if wants_sign_in && who(BEN) {
            ("403 Forbidden", String::new(), String::new())
        } else if wants_sign_in && !who(ANA) {
            let realm = "WWW-Authenticate: Basic realm=\"Web realm\"\r\n";
            ("401 Unauthorized", realm.to_owned(), String::new())
        } else {
            answer(head.first()?, &body, uuid)
        };
        count.fetch_add(1, Ordering::Relaxed);
        let head = format!(
            "HTTP/1.1 {status}\r\n{more}Content-Type: text/xml; charset=\"utf-8\"\r\nContent-Length: {}\r\n\r\n",
            answer.len()
        );
        to.write_all((head + &answer).as_bytes()).ok()?;
    }
}

fn body(from: &mut impl BufRead, length: Option<&str>, coding: Option<&str>) -> Option<String> {
    let mut body = Vec::new();
    if coding.is_some() {
        loop {
            let mut size = String::new();
            from.read_line(&mut size).ok()?;
            let size = usize::from_str_radix(size.trim(), 16).ok()?;
            let mut part = vec![0; size + 2];
            from.read_exact(&mut part).ok()?;
            body.extend(&part[..size]);
            if size == 0 {
                break;
            }
        }
    } else if let Some(length) = length {
        body.resize(length.parse().ok()?, 0);
        from.read_exact(&mut body).ok()?;
    }
    String::from_utf8(body).ok()
}

/// The status, more headers and the text.
fn answer(request: &str, body: &str, uuid: &str) -> (&'static str, String, String) {
    const XML: &str = "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n";
    if request.starts_with("OPTIONS") {
        let headers = format!(
            "DAV: 1,2\r\nDAV: version-control,checkout,working-resource\r\n\
             DAV: merge,baseline,activity,version-controlled-collection\r\n\
             DAV: http://subversion.tigris.org/xmlns/dav/svn/depth\r\n\
             DAV: http://subversion.tigris.org/xmlns/dav/svn/log-revprops\r\n\
             SVN-Youngest-Rev: 1\r\nSVN-Repository-UUID: {uuid}\r\nSVN-Repository-Root: /r\r\n\
             SVN-Repository-MergeInfo: no\r\nSVN-Allow-Bulk-Updates: On\r\n\
             SVN-Me-Resource: /r/!svn/me\r\nSVN-Rev-Stub: /r/!svn/rev\r\n\
             SVN-Rev-Root-Stub: /r/!svn/rvr\r\nSVN-Txn-Stub: /r/!svn/txn\r\n\
             SVN-Txn-Root-Stub: /r/!svn/txr\r\nSVN-VTxn-Stub: /r/!svn/vtxn\r\n\
             SVN-VTxn-Root-Stub: /r/!svn/vtxr\r\n"
        );
        let text = "<D:options-response xmlns:D=\"DAV:\"><D:activity-collection-set>\
                    <D:href>/r/!svn/act/</D:href></D:activity-collection-set></D:options-response>";
        return ("200 OK", headers, format!("{XML}{text}"));
    }
    if request.starts_with("REPORT") && body.contains("log-report") {
        let text = format!(
            "<S:log-report xmlns:S=\"svn:\" xmlns:D=\"DAV:\"><S:log-item>\
             <D:version-name>1</D:version-name><D:comment>{MESSAGE}</D:comment>\
             <D:creator-displayname>ana</D:creator-displayname>\
             <S:date>2026-12-24T23:32:25.798540Z</S:date>\
             <S:added-path node-kind=\"file\" text-mods=\"true\" prop-mods=\"false\">/a.txt</S:added-path>\
             </S:log-item></S:log-report>"
        );
        return ("200 OK", String::new(), format!("{XML}{text}"));
    }
    ("404 Not Found", String::new(), String::new())
}

fn base64(bytes: &[u8]) -> String {
    const LETTERS: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut text = String::new();
    for group in bytes.chunks(3) {
        let at = |i: usize| u32::from(*group.get(i).unwrap_or(&0));
        let bits = at(0) << 16 | at(1) << 8 | at(2);
        for i in 0..4 {
            let letter = LETTERS[(bits >> (18 - 6 * i) & 63) as usize];
            text.push(if i <= group.len() { letter.into() } else { '=' });
        }
    }
    text
}

/// A [`Web`] behind HTTPS.
pub struct SecureWeb {
    pub port: u16,
    pub web: Web,
    folder: TempDir,
    process: Child,
}

impl SecureWeb {
    /// Shows `certificate`, one of those in `tls.ps1`.
    pub fn start(uuid: &str, wants_sign_in: bool, certificate: &str) -> SecureWeb {
        let web = Web::start(uuid, wants_sign_in);
        let folder = tempfile::tempdir().unwrap();
        let script = folder.path().join("tls.ps1");
        fs::write(&script, include_str!("tls.ps1")).unwrap();
        fs::write(folder.path().join("certificate"), certificate).unwrap();
        let mut process = Command::new("powershell.exe")
            .args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"])
            .arg(&script)
            .arg("-Folder")
            .arg(folder.path())
            .args(["-Port", &web.port.to_string()])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        let mut output = BufReader::new(process.stdout.take().unwrap());
        output.read_line(&mut port).unwrap();
        SecureWeb {
            port: port.trim().parse().expect("the relay didn't start"),
            web,
            folder,
            process,
        }
    }

    pub fn show(&self, certificate: &str) {
        fs::write(self.folder.path().join("certificate"), certificate).unwrap();
    }

    pub fn url(&self) -> String {
        format!("https://localhost:{}/r", self.port)
    }

    /// The URL as Subversion names a server.
    pub fn realm(&self) -> String {
        format!("https://localhost:{}", self.port)
    }
}

impl Drop for SecureWeb {
    fn drop(&mut self) {
        // It removes the keys of its certificates, and ends.
        drop(self.process.stdin.take());
        let _ = self.process.wait();
    }
}
