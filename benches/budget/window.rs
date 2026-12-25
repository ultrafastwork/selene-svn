//! Starts a program, drives its window and times what appears on the screen.
//!
//! Every client is timed in the same way, from outside: the window is copied from
//! the screen again and again, and an action lasts until its last visible change.
//! For a new window that is at least the end of the animation with which Windows
//! opens it, about 0.25 s after it shows, whatever the program does.
//! It is over when nothing has moved and no processor time was used for a while.
//! A copy waits for the display, so times are right to about one frame (17 ms).

use std::{
    io::{self, BufRead, BufReader},
    mem,
    os::windows::io::AsRawHandle,
    process::{Child, Command, Stdio},
    ptr,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};

use windows_sys::Win32::{
    Foundation::{HANDLE, HWND, LPARAM, POINT, RECT},
    Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, ClientToScreen, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SRCCOPY, SelectObject,
    },
    Storage::Xps::{PW_CLIENTONLY, PrintWindow},
    System::{
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOBOBJECT_BASIC_ACCOUNTING_INFORMATION,
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicAccountingInformation,
            JobObjectBasicProcessIdList, QueryInformationJobObject, TerminateJobObject,
        },
        ProcessStatus::{
            GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX2,
        },
        Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    },
    UI::Input::KeyboardAndMouse::VK_BACK,
    UI::WindowsAndMessaging::{
        EnumWindows, GetClientRect, GetWindowThreadProcessId, HWND_TOPMOST, IsWindowVisible,
        PW_RENDERFULLCONTENT, PostMessageW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
        WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    },
};

/// How long everything has to be still before an action counts as over.
const QUIET: Duration = Duration::from_millis(1000);
/// Processor time in [`QUIET`] that still counts as still.
const STILL: Duration = Duration::from_millis(50);
/// Fewer changed pixels than this are a blinking text cursor.
const CURSOR: usize = 80;

pub struct App {
    child: Child,
    job: HANDLE,
    pub started: Instant,
    /// What it wrote to its error output, and when.
    pub lines: Arc<Mutex<Vec<(Instant, String)>>>,
}

/// Where the pixels of a window come from.
#[derive(Clone, Copy, PartialEq)]
enum Source {
    Screen,
    /// What the program drew, without the effects of Windows.
    Content,
}

/// A copy of a window's pixels.
#[derive(Clone, PartialEq)]
struct Picture {
    window: usize,
    width: i32,
    height: i32,
    pixels: Vec<u32>,
}

impl App {
    pub fn start(command: &mut Command) -> io::Result<App> {
        command.stdout(Stdio::null()).stderr(Stdio::piped());
        // SAFETY: plain call with no name and the default security.
        let job = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        let started = Instant::now();
        let mut child = command.spawn()?;
        // What it starts is in the job too, such as `svn.exe`.
        // SAFETY: both handles are open.
        if unsafe { AssignProcessToJobObject(job, child.as_raw_handle()) } == 0 {
            let error = io::Error::last_os_error();
            let _ = child.kill();
            return Err(error);
        }
        let lines = Arc::new(Mutex::new(Vec::new()));
        let (errors, written) = (child.stderr.take().expect("a pipe"), lines.clone());
        thread::spawn(move || {
            for line in BufReader::new(errors).lines().map_while(Result::ok) {
                written.lock().unwrap().push((Instant::now(), line));
            }
        });
        Ok(App {
            child,
            job,
            started,
            lines,
        })
    }

    /// The largest window of the program, once it shows.
    pub fn window(&self) -> Option<HWND> {
        struct Search {
            processes: Vec<u32>,
            best: (i64, HWND),
        }
        unsafe extern "system" fn look(window: HWND, search: LPARAM) -> i32 {
            // SAFETY: `search` is the `Search` below, which outlives the call.
            let search = unsafe { &mut *(search as *mut Search) };
            let mut process = 0;
            // SAFETY: plain queries.
            let visible = unsafe {
                GetWindowThreadProcessId(window, &mut process);
                IsWindowVisible(window) != 0
            };
            if visible && search.processes.contains(&process) {
                let area = frame(window);
                let size = i64::from(area.right - area.left) * i64::from(area.bottom - area.top);
                if size > search.best.0.max(40_000) {
                    search.best = (size, window);
                }
            }
            1
        }
        let mut search = Search {
            processes: self.processes(),
            best: (0, ptr::null_mut()),
        };
        // SAFETY: `look` runs only during the call.
        unsafe { EnumWindows(Some(look), (&raw mut search) as LPARAM) };
        Some(search.best.1).filter(|w| !w.is_null())
    }

    /// Whether it runs other programs, such as `svn.exe`.
    pub fn busy(&self) -> bool {
        self.processes().len() > 1
    }

    fn processes(&self) -> Vec<u32> {
        #[repr(C)]
        struct List {
            head: JOBOBJECT_BASIC_PROCESS_ID_LIST,
            rest: [usize; 63],
        }
        // SAFETY: plain data, for which zeros are valid.
        let mut list: List = unsafe { mem::zeroed() };
        self.query(JobObjectBasicProcessIdList, &mut list);
        let count = (list.head.NumberOfProcessIdsInList as usize).min(64);
        // SAFETY: the ids follow each other from the first to the end of `rest`.
        let ids = unsafe {
            std::slice::from_raw_parts((&raw const list.head.ProcessIdList).cast(), count)
        };
        ids.iter().map(|id: &usize| *id as u32).collect()
    }

    fn query<T>(&self, what: i32, into: &mut T) {
        // SAFETY: `into` is the structure `what` names, and as large as said.
        unsafe {
            QueryInformationJobObject(
                self.job,
                what,
                (into as *mut T).cast(),
                size_of::<T>() as u32,
                ptr::null_mut(),
            )
        };
    }

    /// The processor time used so far, with that of ended child processes.
    pub fn processor_time(&self) -> Duration {
        // SAFETY: plain data, for which zeros are valid.
        let mut used: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = unsafe { mem::zeroed() };
        self.query(JobObjectBasicAccountingInformation, &mut used);
        Duration::from_nanos((used.TotalUserTime + used.TotalKernelTime) as u64 * 100)
    }

    /// Processor use over `time`, in percent of one core.
    pub fn processor_use(&self, time: Duration) -> f64 {
        let (start, before) = (Instant::now(), self.processor_time());
        thread::sleep(time);
        (self.processor_time() - before).as_secs_f64() / start.elapsed().as_secs_f64() * 100.0
    }

    /// The memory of its processes in bytes, as Task Manager shows it (the private
    /// working set).
    pub fn memory(&self) -> u64 {
        let of = |id: u32| {
            // SAFETY: plain data, for which zeros are valid.
            let mut counters: PROCESS_MEMORY_COUNTERS_EX2 = unsafe { mem::zeroed() };
            let size = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            counters.cb = size;
            // SAFETY: the structure is as large as said, and the handle is closed.
            unsafe {
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, id);
                if !process.is_null() {
                    let into = (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>();
                    GetProcessMemoryInfo(process, into, size);
                    windows_sys::Win32::Foundation::CloseHandle(process);
                }
            }
            counters.PrivateWorkingSetSize as u64
        };
        self.processes().into_iter().map(of).sum()
    }

    /// Waits until the window is still, and returns the time from the start of the
    /// program to its last visible change.
    pub fn opened(&self, limit: Duration) -> io::Result<Duration> {
        self.settle(Source::Screen, self.started, None, limit)
    }

    /// The same without the animation with which Windows opens a window. Only for a
    /// Ultra SVN that loads nothing: asking makes programs that draw in the classic way
    /// draw again, and hides whether something still runs.
    pub fn drawn(&self, limit: Duration) -> io::Result<Duration> {
        self.settle(Source::Content, self.started, None, limit)
    }

    /// Does `act` to a still window, and times it in the same way.
    pub fn time(&self, limit: Duration, act: impl FnOnce(HWND)) -> io::Result<Duration> {
        let window = self.window().ok_or_else(|| io::Error::other("no window"))?;
        let before = picture(window, Source::Screen);
        let start = Instant::now();
        act(window);
        self.settle(Source::Screen, start, before, limit)
    }

    fn settle(
        &self,
        source: Source,
        start: Instant,
        mut last: Option<Picture>,
        limit: Duration,
    ) -> io::Result<Duration> {
        let mut changed = None;
        // Since when no processor time was used, and how much was before.
        let mut still = (start, self.processor_time());
        loop {
            if start.elapsed() > limit {
                return Err(io::Error::other(format!("not still after {limit:?}")));
            }
            let picture = self.window().and_then(|w| picture(w, source));
            let now = Instant::now();
            if picture.is_some() && differ(&last, &picture) {
                changed = Some(now);
                last = picture;
            }
            let used = self.processor_time();
            // Asking for the content takes processor time by itself.
            if source == Source::Screen && used - still.1 > STILL {
                still = (now, used);
            }
            if last.is_some() && now - still.0 > QUIET && now - changed.unwrap_or(start) > QUIET {
                return changed
                    .map(|at| at - start)
                    .ok_or_else(|| io::Error::other("nothing changed on the screen"));
            }
        }
    }
}
impl Drop for App {
    fn drop(&mut self) {
        // SAFETY: the job is open, and holds only what this program started.
        unsafe {
            TerminateJobObject(self.job, 0);
            windows_sys::Win32::Foundation::CloseHandle(self.job);
        }
        let _ = self.child.wait();
    }
}

fn differ(a: &Option<Picture>, b: &Option<Picture>) -> bool {
    let (Some(a), Some(b)) = (a, b) else {
        return a.is_some() != b.is_some();
    };
    if (a.window, a.width, a.height) != (b.window, b.width, b.height) {
        return true;
    }
    let changed = a.pixels.iter().zip(&b.pixels).filter(|(a, b)| a != b);
    changed.take(CURSOR + 1).count() > CURSOR
}

/// What the program draws itself. The frame around it lets the desktop through.
fn frame(window: HWND) -> RECT {
    let mut area = RECT::default();
    let mut corner = POINT::default();
    // SAFETY: plain queries.
    unsafe {
        GetClientRect(window, &mut area);
        ClientToScreen(window, &mut corner);
    }
    RECT {
        left: corner.x,
        top: corner.y,
        right: corner.x + area.right,
        bottom: corner.y + area.bottom,
    }
}
/// Copies the window, which goes on top of the others so nothing covers it.
fn picture(window: HWND, source: Source) -> Option<Picture> {
    // SAFETY: plain call; it moves nothing and leaves the keyboard where it is.
    unsafe {
        SetWindowPos(
            window,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        )
    };
    let area = frame(window);
    let (width, height) = (area.right - area.left, area.bottom - area.top);
    if width <= 0 || height <= 0 {
        return None;
    }
    let mut pixels = vec![0u32; (width * height) as usize];
    let mut format = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: every object made here is released here, and `pixels` has room for
    // `height` rows of `width` 32-bit pixels.
    let copied = unsafe {
        let screen = GetDC(ptr::null_mut());
        let memory = CreateCompatibleDC(screen);
        let bitmap = CreateCompatibleBitmap(screen, width, height);
        let previous = SelectObject(memory, bitmap);
        let copied = match source {
            Source::Screen => BitBlt(
                memory, 0, 0, width, height, screen, area.left, area.top, SRCCOPY,
            ),
            Source::Content => PrintWindow(window, memory, PW_CLIENTONLY | PW_RENDERFULLCONTENT),
        } != 0;
        SelectObject(memory, previous);
        GetDIBits(
            memory,
            bitmap,
            0,
            height as u32,
            pixels.as_mut_ptr().cast(),
            &mut format,
            DIB_RGB_COLORS,
        );
        DeleteObject(bitmap);
        DeleteDC(memory);
        ReleaseDC(ptr::null_mut(), screen);
        copied
    };
    copied.then_some(Picture {
        window: window as usize,
        width,
        height,
        pixels,
    })
}

fn post(window: HWND, message: u32, wparam: usize, x: i32, y: i32) {
    let at = (y << 16 | x & 0xffff) as LPARAM;
    // SAFETY: plain call; the messages carry no pointers.
    unsafe { PostMessageW(window, message, wparam, at) };
}

/// Clicks at a point in the window. The user's own pointer stays where it is.
pub fn click(window: HWND, (x, y): (i32, i32)) {
    post(window, WM_MOUSEMOVE, 0, x, y);
    post(window, WM_LBUTTONDOWN, 1, x, y);
    post(window, WM_LBUTTONUP, 0, x, y);
}

pub fn type_char(window: HWND, char: char) {
    post(window, WM_CHAR, char as usize, 0, 0);
}

pub fn backspace(window: HWND) {
    post(window, WM_KEYDOWN, usize::from(VK_BACK), 0, 0);
    post(window, WM_KEYUP, usize::from(VK_BACK), 0, 0);
}

/// Turns the wheel over a point by `delta` (120 is a notch, down when negative).
pub fn wheel(window: HWND, (x, y): (i32, i32), delta: i16) {
    let mut at = POINT { x, y };
    // SAFETY: plain call.
    unsafe { ClientToScreen(window, &mut at) };
    let turn = usize::from(delta as u16) << 16;
    post(window, WM_MOUSEWHEEL, turn, at.x, at.y);
}
