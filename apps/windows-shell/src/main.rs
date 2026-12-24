//! Native, zero-dependency Windows desktop launcher for ZenForge.
//!
//! Double-clicking `ZenForge.exe` starts the bundled `bin\zf-server.exe`,
//! waits for `GET /health`, opens a dedicated Edge/Chrome `--app` window, and
//! kills the server again when that window closes. A global Double-Esc handler
//! posts `/computer/kill` without waiting for the browser.

#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

pub const DEFAULT_PORT: u16 = 8787;
pub const DOUBLE_ESC_WINDOW_MS: u64 = 450;
#[cfg(target_os = "windows")]
const HEALTH_TIMEOUT_SECS: u64 = 15;

/// Pure timing predicate for the Double-Esc kill switch: `prev_ms` is the
/// previous Escape timestamp, `now_ms` the current one.
pub fn is_double_esc(prev_ms: Option<u64>, now_ms: u64, window_ms: u64) -> bool {
    prev_ms.is_some_and(|prev| now_ms >= prev && now_ms - prev <= window_ms)
}

/// Builds the raw HTTP/1.1 request that engages the computer-use kill switch.
pub fn build_kill_http_request(port: u16) -> String {
    format!(
        "POST /computer/kill HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    )
}

/// Builds the raw HTTP/1.1 request used to probe server readiness.
pub fn build_health_http_request(port: u16) -> String {
    format!("GET /health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n")
}

#[cfg(target_os = "windows")]
fn main() {
    windows::run();
}

#[cfg(not(target_os = "windows"))]
fn main() {
    println!(
        "ZenForge.exe is a native Windows launcher. This build targets the host platform, so no desktop session is started."
    );
}

#[cfg(target_os = "windows")]
mod windows {
    use std::net::TcpStream;
    use std::os::windows::process::CommandExt;
    use std::path::{Path, PathBuf};
    use std::process::{Child, Command, Stdio};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::thread;
    use std::time::{Duration, Instant};

    use crate::{
        DEFAULT_PORT, DOUBLE_ESC_WINDOW_MS, HEALTH_TIMEOUT_SECS, build_health_http_request,
        build_kill_http_request, is_double_esc,
    };

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const WH_KEYBOARD_LL: i32 = 13;
    const WM_KEYDOWN: usize = 0x0100;
    const WM_SYSKEYDOWN: usize = 0x0104;
    const VK_ESCAPE: usize = 0x1B;
    const LLKHF_INJECTED: u32 = 0x10;
    const ERROR_ALREADY_EXISTS: u32 = 183;

    type Hhook = *mut core::ffi::c_void;

    #[repr(C)]
    struct Point {
        x: i32,
        y: i32,
    }

    #[repr(C)]
    struct Msg {
        hwnd: *mut core::ffi::c_void,
        message: u32,
        w_param: usize,
        l_param: isize,
        time: u32,
        pt: Point,
        l_private: u32,
    }

    #[repr(C)]
    struct KeyboardHookData {
        vk_code: u32,
        scan_code: u32,
        flags: u32,
        time: u32,
        dw_extra_info: usize,
    }

    #[link(name = "user32")]
    unsafe extern "system" {
        fn SetWindowsHookExW(
            id_hook: i32,
            fn_hook: Option<unsafe extern "system" fn(i32, usize, isize) -> isize>,
            h_mod: *mut core::ffi::c_void,
            thread_id: u32,
        ) -> Hhook;
        fn CallNextHookEx(id_hook: Hhook, n_code: i32, w_param: usize, l_param: isize) -> isize;
        fn GetMessageW(
            msg: *mut Msg,
            hwnd: *mut core::ffi::c_void,
            filter_min: u32,
            filter_max: u32,
        ) -> i32;
        fn PostThreadMessageW(thread_id: u32, msg: u32, w_param: usize, l_param: isize) -> i32;
        fn GetCurrentThreadId() -> u32;
        fn MessageBoxW(
            hwnd: *mut core::ffi::c_void,
            text: *const u16,
            caption: *const u16,
            kind: u32,
        ) -> i32;
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateMutexW(
            attrs: *mut core::ffi::c_void,
            initial_owner: i32,
            name: *const u16,
        ) -> *mut core::ffi::c_void;
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn show_error(message: &str) {
        let text = wide(message);
        let caption = wide("ZenForge");
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                0x0000_0010,
            );
        }
    }

    /// Single-instance guard: if another `ZenForge.exe` already holds this
    /// named mutex, exit instead of starting a second server.
    fn acquire_single_instance() -> Option<*mut core::ffi::c_void> {
        let name = wide("Local\\ZenForge-Launcher-SingleInstance");
        unsafe {
            let handle = CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr());
            if handle.is_null() {
                return None;
            }
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(0) as u32;
            if err == ERROR_ALREADY_EXISTS {
                None
            } else {
                Some(handle)
            }
        }
    }

    fn now_ms_instant(epoch: Instant) -> u64 {
        epoch.elapsed().as_millis() as u64
    }

    fn loopback_http(port: u16, request: &str) -> Option<String> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(500)).ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        use std::io::{Read, Write};
        stream.write_all(request.as_bytes()).ok()?;
        let mut buffer = [0u8; 512];
        let read = stream.read(&mut buffer).ok()?;
        if read == 0 {
            return None;
        }
        Some(String::from_utf8_lossy(&buffer[..read]).into_owned())
    }

    fn is_healthy(port: u16) -> bool {
        loopback_http(port, &build_health_http_request(port)).is_some_and(|response| {
            response.starts_with("HTTP/1.1 200") || response.starts_with("HTTP/1.0 200")
        })
    }

    fn wait_until_healthy(port: u16, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if is_healthy(port) {
                return true;
            }
            thread::sleep(Duration::from_millis(100));
        }
        is_healthy(port)
    }

    fn send_kill(port: u16) {
        let _ = loopback_http(port, &build_kill_http_request(port));
    }

    static ESC_EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    static LAST_ESC_MS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    static HAS_LAST_ESC: AtomicBool = AtomicBool::new(false);
    static ACTIVE_PORT: std::sync::atomic::AtomicU16 =
        std::sync::atomic::AtomicU16::new(DEFAULT_PORT);

    fn pick_free_port(preferred: u16) -> u16 {
        if let Ok(listener) = std::net::TcpListener::bind(("127.0.0.1", preferred)) {
            drop(listener);
            return preferred;
        }
        std::net::TcpListener::bind(("127.0.0.1", 0))
            .and_then(|listener| listener.local_addr())
            .map(|addr| addr.port())
            .unwrap_or(preferred)
    }

    fn handle_escape_at(now_ms_value: u64) -> bool {
        // Atomic read-modify-write so the hook stays correct even if a second
        // keyboard hook instance ever runs.
        let first = LAST_ESC_MS.load(Ordering::Relaxed);
        let previous = if HAS_LAST_ESC.swap(false, Ordering::AcqRel) {
            Some(first)
        } else {
            None
        };
        if is_double_esc(previous, now_ms_value, DOUBLE_ESC_WINDOW_MS) {
            return true;
        }
        LAST_ESC_MS.store(now_ms_value, Ordering::Release);
        HAS_LAST_ESC.store(true, Ordering::Release);
        false
    }

    unsafe extern "system" fn keyboard_hook_proc(
        n_code: i32,
        w_param: usize,
        l_param: isize,
    ) -> isize {
        if n_code >= 0 {
            // SAFETY: Windows passes a KBDLLHOOKSTRUCT pointer in l_param for
            // WH_KEYBOARD_LL hook invocations while n_code >= 0.
            let data = unsafe { &*(l_param as *const KeyboardHookData) };
            let is_keydown = w_param == WM_KEYDOWN || w_param == WM_SYSKEYDOWN;
            let injected = data.flags & LLKHF_INJECTED != 0;
            if is_keydown && !injected && data.vk_code as usize == VK_ESCAPE {
                let epoch = ESC_EPOCH.get_or_init(Instant::now);
                if handle_escape_at(now_ms_instant(*epoch)) {
                    send_kill(ACTIVE_PORT.load(Ordering::Relaxed));
                }
            }
        }
        // SAFETY: chaining to the next hook is required by the hook contract.
        unsafe { CallNextHookEx(std::ptr::null_mut(), n_code, w_param, l_param) }
    }

    fn install_keyboard_hook() -> Hhook {
        unsafe {
            SetWindowsHookExW(
                WH_KEYBOARD_LL,
                Some(keyboard_hook_proc),
                std::ptr::null_mut(),
                0,
            )
        }
    }

    /// Processes low-level keyboard hook messages on the calling thread until
    /// `stop` is set and the quit message is delivered. The hook must be
    /// installed on the same thread that pumps messages.
    fn keyboard_hook_loop(stop: Arc<AtomicBool>) {
        let _ = ESC_EPOCH.get_or_init(Instant::now);
        let hook = install_keyboard_hook();
        let mut msg = Msg {
            hwnd: std::ptr::null_mut(),
            message: 0,
            w_param: 0,
            l_param: 0,
            time: 0,
            pt: Point { x: 0, y: 0 },
            l_private: 0,
        };
        unsafe {
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                if stop.load(Ordering::SeqCst) {
                    break;
                }
            }
        }
        let _ = hook;
    }

    fn spawn_keyboard_hook_thread() -> (u32, Arc<AtomicBool>) {
        let stop = Arc::new(AtomicBool::new(false));
        let thread_id_slot = Arc::new(std::sync::Mutex::new(0u32));
        let stop_for_thread = Arc::clone(&stop);
        let slot = Arc::clone(&thread_id_slot);
        thread::spawn(move || {
            if let Ok(mut guard) = slot.lock() {
                *guard = unsafe { GetCurrentThreadId() };
            }
            keyboard_hook_loop(stop_for_thread);
        });
        let mut thread_id = 0;
        for _ in 0..50 {
            if let Ok(guard) = thread_id_slot.lock() {
                if *guard != 0 {
                    thread_id = *guard;
                    break;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        (thread_id, stop)
    }

    fn stop_keyboard_hook(thread_id: u32, stop: &AtomicBool) {
        stop.store(true, Ordering::SeqCst);
        if thread_id != 0 {
            const WM_QUIT: u32 = 0x0012;
            unsafe {
                PostThreadMessageW(thread_id, WM_QUIT, 0, 0);
            }
        }
    }

    fn exe_dir() -> Option<PathBuf> {
        std::env::current_exe()
            .ok()
            .and_then(|path| path.parent().map(Path::to_path_buf))
    }

    fn temp_profile_dir() -> PathBuf {
        std::env::temp_dir().join("zenforge-edge-profile")
    }

    fn find_browser(program: &str) -> Option<PathBuf> {
        let mut candidates: Vec<PathBuf> = Vec::new();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let base = PathBuf::from(local);
            candidates.push(
                base.join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
            candidates.push(
                base.join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
        if let Ok(program_files) = std::env::var("PROGRAMFILES(X86)") {
            let base = PathBuf::from(program_files);
            candidates.push(
                base.join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
            candidates.push(
                base.join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
        if let Ok(program_files) = std::env::var("PROGRAMFILES") {
            let base = PathBuf::from(program_files);
            candidates.push(
                base.join("Microsoft")
                    .join("Edge")
                    .join("Application")
                    .join("msedge.exe"),
            );
            candidates.push(
                base.join("Google")
                    .join("Chrome")
                    .join("Application")
                    .join("chrome.exe"),
            );
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                candidates.push(dir.join(program));
            }
        }
        candidates.into_iter().find(|path| path.is_file())
    }

    fn launch_app_window(port: u16) -> Result<Child, String> {
        let url = format!("http://127.0.0.1:{port}");
        let profile = temp_profile_dir();
        let _ = std::fs::create_dir_all(&profile);

        let browser = find_browser("msedge.exe").or_else(|| find_browser("chrome.exe"));
        if let Some(browser) = browser {
            let mut command = Command::new(browser);
            command
                .arg(format!("--app={url}"))
                .arg(format!("--user-data-dir={}", profile.display()))
                .arg("--no-first-run")
                .arg("--no-default-browser-check")
                .arg("--disable-features=msEdgeSidebarV2")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            return command
                .spawn()
                .map_err(|error| format!("failed to launch browser: {error}"));
        }

        // Last resort: let Windows open the default browser.
        let mut command = Command::new("cmd.exe");
        command
            .arg("/C")
            .arg("start")
            .arg("")
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        command
            .spawn()
            .map_err(|error| format!("failed to open default browser: {error}"))
    }

    struct ServerProcess {
        child: Option<Child>,
    }

    impl ServerProcess {
        fn start(exe_dir: &Path, port: u16) -> Result<Self, String> {
            let server = exe_dir.join("bin").join("zf-server.exe");
            if !server.is_file() {
                return Err(format!(
                    "Missing bundled server at {}\n\nPlace zf-server.exe in the bin folder next to ZenForge.exe.",
                    server.display()
                ));
            }
            let ui = exe_dir.join("ui");
            if !ui.is_dir() {
                return Err(format!(
                    "Missing bundled UI at {}\n\nPlace the built ui folder next to ZenForge.exe.",
                    ui.display()
                ));
            }
            let mut command = Command::new(&server);
            command
                .current_dir(exe_dir)
                .arg("--addr")
                .arg(format!("127.0.0.1:{port}"))
                .arg("--ui-dir")
                .arg(&ui)
                .arg("--streaming")
                .arg("--subagents")
                .arg("--computer-use")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW);
            for key in [
                "HTTPS_PROXY",
                "HTTP_PROXY",
                "https_proxy",
                "http_proxy",
                "ALL_PROXY",
                "all_proxy",
            ] {
                command.env_remove(key);
            }
            let child = command
                .spawn()
                .map_err(|error| format!("failed to start zf-server.exe: {error}"))?;
            Ok(Self { child: Some(child) })
        }

        fn kill(&mut self) {
            if let Some(mut child) = self.child.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
    }

    impl Drop for ServerProcess {
        fn drop(&mut self) {
            self.kill();
        }
    }

    pub fn run() {
        let Some(mutex) = acquire_single_instance() else {
            return;
        };
        let dir = match exe_dir() {
            Some(dir) => dir,
            None => {
                show_error("Could not resolve the ZenForge installation directory.");
                return;
            }
        };

        let port = pick_free_port(DEFAULT_PORT);
        ACTIVE_PORT.store(port, Ordering::Relaxed);

        let mut server = match ServerProcess::start(&dir, port) {
            Ok(server) => server,
            Err(message) => {
                show_error(&message);
                return;
            }
        };

        if !wait_until_healthy(port, Duration::from_secs(HEALTH_TIMEOUT_SECS)) {
            server.kill();
            show_error(&format!(
                "The local ZenForge server did not become ready within 15 seconds on 127.0.0.1:{port}."
            ));
            return;
        }

        let (hook_thread_id, hook_stop) = spawn_keyboard_hook_thread();

        let window_result = launch_app_window(port);
        match window_result {
            Ok(mut window) => {
                let _ = window.wait();
            }
            Err(message) => {
                show_error(&message);
            }
        }

        stop_keyboard_hook(hook_thread_id, &hook_stop);
        server.kill();
        // Keep the single-instance mutex alive until shutdown completes; the
        // handle is released by the OS when this process exits.
        let _ = mutex;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        DOUBLE_ESC_WINDOW_MS, build_health_http_request, build_kill_http_request, is_double_esc,
    };

    #[test]
    fn double_esc_detects_two_presses_within_window() {
        assert!(is_double_esc(Some(1000), 1450, DOUBLE_ESC_WINDOW_MS));
        assert!(is_double_esc(Some(1000), 1100, DOUBLE_ESC_WINDOW_MS));
    }

    #[test]
    fn double_esc_rejects_slow_or_missing_previous_press() {
        assert!(!is_double_esc(Some(1000), 1451, DOUBLE_ESC_WINDOW_MS));
        assert!(!is_double_esc(Some(1000), 2000, DOUBLE_ESC_WINDOW_MS));
        assert!(!is_double_esc(None, 1000, DOUBLE_ESC_WINDOW_MS));
    }

    #[test]
    fn double_esc_tolerates_unsorted_timestamps() {
        assert!(!is_double_esc(Some(2000), 1000, DOUBLE_ESC_WINDOW_MS));
    }

    #[test]
    fn kill_request_is_raw_post_on_loopback() {
        let request = build_kill_http_request(8787);
        assert!(request.starts_with("POST /computer/kill HTTP/1.1\r\n"));
        assert!(request.contains("Host: 127.0.0.1:8787\r\n"));
        assert!(request.contains("Content-Length: 0\r\n"));
        assert!(request.contains("Connection: close\r\n"));
        assert!(request.ends_with("\r\n\r\n"));
    }

    #[test]
    fn health_request_is_raw_get_on_loopback() {
        let request = build_health_http_request(8787);
        assert_eq!(
            request,
            "GET /health HTTP/1.1\r\nHost: 127.0.0.1:8787\r\nConnection: close\r\n\r\n"
        );
    }

    #[test]
    fn requests_use_the_requested_port() {
        assert!(build_kill_http_request(9001).contains("Host: 127.0.0.1:9001\r\n"));
        assert!(build_health_http_request(9001).contains("Host: 127.0.0.1:9001\r\n"));
        assert!(!build_health_http_request(9001).contains("8787"));
    }
}
