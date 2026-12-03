//! What the page needs from Windows: Steam's folder from the registry, a folder change
//! notification that a closed connection can stop, and Ctrl+C stopping the server cleanly.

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
    flag: std::sync::Arc<std::sync::atomic::AtomicBool>,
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
            Stop {
                flag: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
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
        self.flag.store(true, std::sync::atomic::Ordering::SeqCst);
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

/// Off Windows there is no watch (the game, and so the play-now consumer, only runs there).
#[cfg(not(windows))]
pub fn watch_dir(_dir: &str, _stop: &Stop, _changed: impl FnMut()) -> Result<(), String> {
    Err("directory watching is only implemented on Windows".to_string())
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

#[cfg(not(windows))]
pub fn on_interrupt(addr: std::net::SocketAddr) {
    let _ = WAKE.set(addr);
}
