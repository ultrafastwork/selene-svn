//! A Subversion server on this computer only, and a way to hold its answers.

use std::{
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

/// `svnserve` on a port of its own, which ends with the test.
pub struct Server {
    process: Child,
    pub port: u16,
}

impl Server {
    pub fn start(repository: &Path) -> Server {
        // A port that was free a moment ago.
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let process = Command::new(super::svn_program().with_file_name("svnserve.exe"))
            .args(["--daemon", "--foreground", "--listen-host", "127.0.0.1"])
            .args(["--listen-port", &port.to_string(), "--root"])
            .arg(repository)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let server = Server { process, port };
        for _ in 0..100 {
            if TcpStream::connect(("127.0.0.1", port)).is_ok() {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }
        server
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

/// Stands between `svn` and a [`Server`], and can hold an answer midway, so a test
/// can act during an update however fast the computer is.
pub struct Relay {
    pub port: u16,
    held: Arc<AtomicBool>,
}

/// How much of an answer passes while it is held.
const PASSES: usize = 20_000;

impl Relay {
    pub fn to(server: &Server) -> Relay {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let held = Arc::new(AtomicBool::new(false));
        let (to, hold) = (server.port, held.clone());
        thread::spawn(move || {
            for client in listener.incoming() {
                let (Ok(client), Ok(server)) = (client, TcpStream::connect(("127.0.0.1", to)))
                else {
                    continue;
                };
                let (from, into) = (client.try_clone().unwrap(), server.try_clone().unwrap());
                thread::spawn(move || pass(from, into, None));
                let hold = hold.clone();
                thread::spawn(move || pass(server, client, Some(&hold)));
            }
        });
        Relay { port, held }
    }

    pub fn hold(&self) {
        self.held.store(true, Ordering::Release);
    }

    pub fn release(&self) {
        self.held.store(false, Ordering::Release);
    }
}

fn pass(mut from: TcpStream, mut to: TcpStream, held: Option<&AtomicBool>) {
    let (mut buffer, mut passed) = ([0; 4096], 0);
    while let Ok(length @ 1..) = from.read(&mut buffer) {
        while passed > PASSES && held.is_some_and(|h| h.load(Ordering::Acquire)) {
            thread::sleep(Duration::from_millis(10));
        }
        if to.write_all(&buffer[..length]).is_err() {
            break;
        }
        passed += length;
    }
    let _ = from.shutdown(Shutdown::Both);
    let _ = to.shutdown(Shutdown::Both);
}
