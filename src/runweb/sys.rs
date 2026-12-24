//! What the page needs from the OS (Windows or Linux): Steam's folder from the Windows
//! registry, a folder change notification that a closed connection can stop, and Ctrl+C
//! stopping the server cleanly.

/// HKCU\Software\Valve\Steam\SteamPath, as Sts2PathDiscovery.props reads it.
#[cfg(windows)]
pub fn steam_path_from_registry() -> Option<String> {
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, REG_EXPAND_SZ, REG_SZ, RegCloseKey,
        RegOpenKeyExW, RegQueryValueExW,
    };
    let wide = |s: &str| {
        s.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let subkey = wide(r"Software\Valve\Steam");
    let name = wide("SteamPath");
    // SAFETY: plain registry calls on buffers this function owns; the key is closed below.
    unsafe {
        let mut key: HKEY = std::ptr::null_mut();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_QUERY_VALUE,
            &mut key,
        ) != 0
        {
            return None;
        }
        let mut kind = 0u32;
        let mut size = 0u32;
        let mut out = None;
        if RegQueryValueExW(
            key,
            name.as_ptr(),
            std::ptr::null(),
            &mut kind,
            std::ptr::null_mut(),
            &mut size,
        ) == 0
            && (kind == REG_SZ || kind == REG_EXPAND_SZ)
        {
            let mut buf = vec![0u16; (size as usize).div_ceil(2) + 1];
            let mut len = (buf.len() * 2) as u32;
            if RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                buf.as_mut_ptr().cast(),
                &mut len,
            ) == 0
            {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                out = Some(String::from_utf16_lossy(&buf[..n]));
            }
        }
        RegCloseKey(key);
        out
    }
}

#[cfg(not(windows))]
pub fn steam_path_from_registry() -> Option<String> {
    None
}

/// A way to stop a folder watch from another thread.
#[derive(Clone)]
pub struct Stop {
    #[cfg(windows)]
    event: std::sync::Arc<Handle>,
    #[cfg(not(windows))]
    event: std::sync::Arc<std::os::fd::OwnedFd>,
}

#[cfg(windows)]
struct Handle(windows_sys::Win32::Foundation::HANDLE);

#[cfg(windows)]
unsafe impl Send for Handle {}
#[cfg(windows)]
unsafe impl Sync for Handle {}

#[cfg(windows)]
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: the event was created by Stop::new and is closed once, here.
        unsafe {
            windows_sys::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

impl Stop {
    pub fn new() -> Stop {
        #[cfg(windows)]
        {
            // SAFETY: a manual-reset, unsignaled, unnamed event.
            let h = unsafe {
                windows_sys::Win32::System::Threading::CreateEventW(
                    std::ptr::null(),
                    1,
                    0,
                    std::ptr::null(),
                )
            };
            Stop {
                event: std::sync::Arc::new(Handle(h)),
            }
        }
        #[cfg(not(windows))]
        {
            use std::os::fd::{FromRawFd, OwnedFd};
            // SAFETY: a new eventfd, owned here once it is known to be valid.
            let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
            assert!(fd >= 0, "eventfd: {}", std::io::Error::last_os_error());
            Stop {
                event: std::sync::Arc::new(unsafe { OwnedFd::from_raw_fd(fd) }),
            }
        }
    }

    pub fn stop(&self) {
        #[cfg(windows)]
        // SAFETY: the event handle lives as long as self.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(self.event.0);
        }
        #[cfg(not(windows))]
        {
            use std::os::fd::AsRawFd;
            let one = 1u64;
            // SAFETY: writes eight bytes to an eventfd that lives as long as self. It is never
            // read, so it stays signaled, like the manual-reset event on Windows.
            unsafe {
                libc::write(self.event.as_raw_fd(), (&raw const one).cast(), 8);
            }
        }
    }
}

impl Default for Stop {
    fn default() -> Self {
        Self::new()
    }
}

/// Calls `changed` each time a file in `dir` is created, deleted, renamed or written, until
/// `stop` is signaled. It blocks on a Windows change notification together with the stop
/// event, so nothing polls.
#[cfg(windows)]
pub fn watch_dir(dir: &str, stop: &Stop, mut changed: impl FnMut()) -> Result<(), String> {
    use windows_sys::Win32::Foundation::{INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FindCloseChangeNotification,
        FindFirstChangeNotificationW, FindNextChangeNotification,
    };
    use windows_sys::Win32::System::Threading::{INFINITE, WaitForMultipleObjects};
    crate::rundb::mkdir_all(dir)?;
    let wide: Vec<u16> = dir.encode_utf16().chain(std::iter::once(0)).collect();
    let err = |_: &str| {
        format!(
            "watch {dir}: {}",
            crate::rundb::os_text(&std::io::Error::last_os_error())
        )
    };
    // SAFETY: the notification handle is closed on every path out; the stop event outlives
    // the wait.
    unsafe {
        let note = FindFirstChangeNotificationW(
            wide.as_ptr(),
            0,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
        );
        if note == INVALID_HANDLE_VALUE {
            return Err(err(""));
        }
        let handles = [note, stop.event.0];
        let result = loop {
            let which = WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE);
            if which != WAIT_OBJECT_0 {
                break Ok(());
            }
            changed();
            if FindNextChangeNotification(note) == 0 {
                break Err(err(""));
            }
        };
        FindCloseChangeNotification(note);
        result
    }
}

/// The same on Linux: it blocks on inotify together with the stop event.
#[cfg(not(windows))]
pub fn watch_dir(dir: &str, stop: &Stop, mut changed: impl FnMut()) -> Result<(), String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    crate::rundb::mkdir_all(dir)?;
    let err = |e: std::io::Error| format!("watch {dir}: {}", crate::rundb::os_text(&e));
    let path = std::ffi::CString::new(dir).map_err(|e| format!("watch {dir}: {e}"))?;
    // SAFETY: a new inotify descriptor, owned (and so closed on every path out) once valid.
    let raw = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
    if raw < 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    let note = unsafe { OwnedFd::from_raw_fd(raw) };
    let mask = libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO
        | libc::IN_MODIFY
        | libc::IN_CLOSE_WRITE;
    // SAFETY: path is a NUL-terminated string that outlives the call.
    if unsafe { libc::inotify_add_watch(note.as_raw_fd(), path.as_ptr(), mask) } < 0 {
        return Err(err(std::io::Error::last_os_error()));
    }
    let poll_in = |fd| libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let mut fds = [poll_in(note.as_raw_fd()), poll_in(stop.event.as_raw_fd())];
    let mut buf = [0u8; 4096];
    loop {
        // SAFETY: both descriptors outlive the wait, and the count matches the array.
        if unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) } < 0 {
            let e = std::io::Error::last_os_error();
            if e.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err(e));
        }
        if fds[1].revents != 0 {
            return Ok(());
        }
        // Only that something changed matters, so the events are drained unread.
        // SAFETY: reads at most buf's length into buf.
        while unsafe { libc::read(note.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
        changed();
    }
}

static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WAKE: std::sync::OnceLock<std::net::SocketAddr> = std::sync::OnceLock::new();

/// Whether Ctrl+C (or Ctrl+Break) has asked the server to stop.
pub fn interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst)
}

/// Ctrl+C and Ctrl+Break stop the server, as Go's signal.NotifyContext(os.Interrupt) did:
/// the accept loop is woken by a connection to its own address.
#[cfg(windows)]
pub fn on_interrupt(addr: std::net::SocketAddr) {
    use windows_sys::Win32::System::Console::{
        CTRL_BREAK_EVENT, CTRL_C_EVENT, SetConsoleCtrlHandler,
    };
    unsafe extern "system" fn handler(kind: u32) -> i32 {
        if kind == CTRL_C_EVENT || kind == CTRL_BREAK_EVENT {
            INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
            if let Some(a) = WAKE.get() {
                let _ = std::net::TcpStream::connect_timeout(a, std::time::Duration::from_secs(1));
            }
            return 1;
        }
        0
    }
    let _ = WAKE.set(addr);
    // SAFETY: registers a handler that only touches statics.
    unsafe {
        SetConsoleCtrlHandler(Some(handler), 1);
    }
}

/// The write end of the pipe the signal handler wakes the server through.
#[cfg(not(windows))]
static SIGNAL_PIPE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);

/// Ctrl+C (SIGINT) and SIGTERM on Linux. A signal handler may do almost nothing safely, so it
/// only writes to a pipe; a thread waiting on that pipe wakes the accept loop.
#[cfg(not(windows))]
pub fn on_interrupt(addr: std::net::SocketAddr) {
    use std::sync::atomic::Ordering::SeqCst;
    extern "C" fn handler(_: libc::c_int) {
        // SAFETY: write is async-signal-safe, and the pipe is never closed.
        unsafe {
            libc::write(SIGNAL_PIPE.load(SeqCst), [1u8].as_ptr().cast(), 1);
        }
    }
    if WAKE.set(addr).is_err() {
        return;
    }
    let mut ends = [0 as libc::c_int; 2];
    // SAFETY: pipe2 fills the two descriptors; the handler only touches a static.
    unsafe {
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            return; // the default action still ends the process
        }
        SIGNAL_PIPE.store(ends[1], SeqCst);
        let h = handler as extern "C" fn(libc::c_int);
        libc::signal(libc::SIGINT, h as libc::sighandler_t);
        libc::signal(libc::SIGTERM, h as libc::sighandler_t);
    }
    std::thread::spawn(move || {
        let mut b = [0u8; 1];
        loop {
            // SAFETY: reads one byte into b.
            let n = unsafe { libc::read(ends[0], b.as_mut_ptr().cast(), 1) };
            if n == 1 {
                break;
            }
            if n == 0 || std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
                return;
            }
        }
        INTERRUPTED.store(true, SeqCst);
        let _ = std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn watch_reports_a_change_and_stops() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap().to_string();
        let stop = Stop::new();
        let (tx, rx) = mpsc::channel();
        let (done_tx, done_rx) = mpsc::channel();
        let watch_stop = stop.clone();
        let watched = path.clone();
        std::thread::spawn(move || {
            let r = watch_dir(&watched, &watch_stop, || {
                let _ = tx.send(());
            });
            let _ = done_tx.send(r);
        });
        // The watch starts on its own thread: write until it answers.
        let seen = (0..100).any(|i| {
            std::fs::write(dir.path().join(format!("{i}.json")), b"x").unwrap();
            rx.recv_timeout(Duration::from_millis(100)).is_ok()
        });
        assert!(seen, "no change was reported");
        stop.stop();
        assert_eq!(done_rx.recv_timeout(Duration::from_secs(5)), Ok(Ok(())));
    }
}
