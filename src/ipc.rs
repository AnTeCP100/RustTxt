//! Single instance: opening a file while a BigEdit window runs adds a tab to that window.
//! The first GUI process owns a named pipe (per user and session); later ones send their paths and exit.
//! Compare / merge processes never take part (SVN waits for their exit code).

use eframe::egui;
use std::path::PathBuf;
use std::sync::atomic::AtomicIsize;
use std::sync::mpsc::Receiver;
use std::sync::{Arc, OnceLock};

/// Running window's side: paths from later processes
pub struct Server {
    pub rx: Receiver<Vec<PathBuf>>,
    pub wake: Arc<Wake>,
}

/// What the listener thread needs to show the window: set once the GUI is up
#[derive(Default)]
pub struct Wake {
    pub ctx: OnceLock<egui::Context>,
    /// Native window handle (HWND), 0 until the first frame
    pub hwnd: AtomicIsize,
}

/// Message header; the paths follow, one per line
const MAGIC: &str = "BIGEDIT1";
/// Upper bound for one message
const MAX_MSG: u64 = 1 << 20;

#[cfg(windows)]
mod imp {
    use super::*;
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io::{Read, Write};
    use std::os::windows::io::FromRawHandle;
    use std::sync::atomic::Ordering;

    type Handle = *mut c_void;
    const INVALID_HANDLE: Handle = -1isize as Handle;
    const PIPE_ACCESS_INBOUND: u32 = 0x1;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x8;
    const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_PIPE_CONNECTED: u32 = 535;
    const ASFW_ANY: u32 = u32::MAX;
    const SW_RESTORE: i32 = 9;

    #[link(name = "kernel32")]
    extern "system" {
        fn CreateNamedPipeW(name: *const u16, open: u32, mode: u32, max: u32, out: u32, inb: u32, timeout: u32, sa: *mut c_void) -> Handle;
        fn ConnectNamedPipe(h: Handle, ov: *mut c_void) -> i32;
        fn WaitNamedPipeW(name: *const u16, timeout: u32) -> i32;
        fn CloseHandle(h: Handle) -> i32;
        fn GetLastError() -> u32;
        fn GetCurrentProcessId() -> u32;
        fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn AllowSetForegroundWindow(pid: u32) -> i32;
        fn SetForegroundWindow(hwnd: isize) -> i32;
        fn ShowWindow(hwnd: isize, cmd: i32) -> i32;
        fn IsIconic(hwnd: isize) -> i32;
    }

    /// \\.\pipe\BigEdit-<user>-<session>: one running window per user per logon session
    fn pipe_name() -> String {
        let user = std::env::var("USERNAME").unwrap_or_default().replace('\\', "_");
        let mut session = 0;
        // SAFETY: writes into a local u32
        unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) };
        format!(r"\\.\pipe\BigEdit-{user}-{session}")
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(Some(0)).collect()
    }

    /// Send paths to the running window; false if there is none (or it cannot be reached)
    pub fn send(paths: &[PathBuf]) -> bool {
        let name = pipe_name();
        for _ in 0..3 {
            match OpenOptions::new().write(true).open(&name) {
                Ok(mut f) => {
                    // Let the running window take the foreground (we got it from Explorer's click)
                    // SAFETY: plain call
                    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
                    let mut msg = format!("{MAGIC}\n");
                    for p in paths {
                        let p = std::path::absolute(p).unwrap_or_else(|_| p.clone());
                        msg.push_str(&p.to_string_lossy());
                        msg.push('\n');
                    }
                    return f.write_all(msg.as_bytes()).is_ok();
                }
                // All instances busy for a moment: wait for the next one
                // SAFETY: valid NUL-terminated name
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => unsafe {
                    WaitNamedPipeW(wide(&name).as_ptr(), 2000);
                },
                // Not found (no window) or access denied (window runs elevated): start a new window
                Err(_) => return false,
            }
        }
        false
    }

    fn create(name: &[u16], first: bool) -> Option<Handle> {
        let open = PIPE_ACCESS_INBOUND | if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { 0 };
        // SAFETY: valid name; default security (same user only); byte mode, blocking
        let h = unsafe { CreateNamedPipeW(name.as_ptr(), open, PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 0, 64 * 1024, 0, std::ptr::null_mut()) };
        (h != INVALID_HANDLE).then_some(h)
    }

    /// Become the running window; None if another process already owns the pipe
    pub fn serve() -> Option<Server> {
        let name = wide(&pipe_name());
        let first = create(&name, true)?;
        let (tx, rx) = std::sync::mpsc::channel();
        let wake = Arc::new(Wake::default());
        let w = wake.clone();
        // Raw handles are not Send: pass the value
        let first = first as isize;
        std::thread::Builder::new()
            .name("ipc".into())
            .spawn(move || {
                let mut h = first as Handle;
                loop {
                    // SAFETY: h is a pipe instance we created
                    let ok = unsafe { ConnectNamedPipe(h, std::ptr::null_mut()) != 0 || GetLastError() == ERROR_PIPE_CONNECTED };
                    // Next instance before reading, so a following client never finds no pipe
                    let next = create(&name, false);
                    if ok {
                        // SAFETY: owns h; closed when f drops
                        let f = unsafe { File::from_raw_handle(h) };
                        let mut s = String::new();
                        if f.take(MAX_MSG).read_to_string(&mut s).is_ok() {
                            if let Some(paths) = parse(&s) {
                                if tx.send(paths).is_err() {
                                    return;
                                }
                                raise(&w);
                            }
                        }
                    } else {
                        // SAFETY: owns h
                        unsafe { CloseHandle(h) };
                    }
                    match next {
                        Some(n) => h = n,
                        None => return,
                    }
                }
            })
            .ok()?;
        Some(Server { rx, wake })
    }

    /// Restore and bring the window to front, then wake the GUI loop
    fn raise(w: &Wake) {
        let hwnd = w.hwnd.load(Ordering::Relaxed);
        if hwnd != 0 {
            // SAFETY: plain calls on our own window
            unsafe {
                if IsIconic(hwnd) != 0 {
                    ShowWindow(hwnd, SW_RESTORE);
                }
                SetForegroundWindow(hwnd);
            }
        }
        if let Some(ctx) = w.ctx.get() {
            ctx.request_repaint();
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;
    pub fn send(_: &[PathBuf]) -> bool {
        false
    }
    pub fn serve() -> Option<Server> {
        None
    }
}

pub use imp::{send, serve};

/// Paths from one message; None if it is not ours
fn parse(s: &str) -> Option<Vec<PathBuf>> {
    let mut lines = s.lines();
    (lines.next()? == MAGIC).then(|| lines.filter(|l| !l.is_empty()).map(PathBuf::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_message() {
        assert_eq!(parse("BIGEDIT1\nC:\\a b\\x.txt\n\nD:\\y.log\n"), Some(vec![PathBuf::from("C:\\a b\\x.txt"), PathBuf::from("D:\\y.log")]));
        assert_eq!(parse("BIGEDIT1\n"), Some(vec![]));
        assert_eq!(parse("HELLO\nC:\\x"), None);
        assert_eq!(parse(""), None);
    }
}
