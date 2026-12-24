//! Devez Vibe's own Chrome window, shared by every Claude and Codex session.
//!
//! chrome-devtools-mcp launches Chrome on one profile per process: a second session
//! failed with "browser is already running", and the `--isolated` workaround lost every
//! sign-in when its session ended. Here one Chrome keeps a persistent profile under
//! %LOCALAPPDATA%\DevezVibe and a local debugging port, and each session's
//! chrome-devtools-mcp connects to it (`--autoConnect --userDataDir` reads the port from
//! DevToolsActivePort), so a sign-in made once stays and sessions only add tabs.
//!
//! The dvz main process starts that Chrome when a session first needs it
//! (`serve_launcher`): a backend's job object ends its whole process tree when the
//! session closes, which would take the window away from every other session. The last
//! dvz to exit, also by its console window closing, closes it again (`close_when_last`),
//! and so does half an hour without a tool call (`close_if_idle`): the debugging port,
//! which has no authentication, stays open only while agents use the window.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Stdio};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime};

use serde_json::{Value, json};

const MCP_PACKAGE: &str = "chrome-devtools-mcp@1.12.0";
pub const SUBCOMMAND: &str = "chrome-mcp";
pub const DEFAULT_CODEX_ENV: &str = "DEVEZ_DEFAULT_CODEX_CHROME";
pub const DEFAULT_CODEX_KEY: &str = "codex_default_chrome";

pub fn default_codex_enabled() -> bool {
    cfg!(test) || crate::state::vibe_settings_path().is_some_and(|path| default_codex_enabled_at(&path))
}

pub(crate) fn default_codex_enabled_at(path: &Path) -> bool {
    let Ok((_, settings)) = crate::state::read_vibe_settings_at(path) else { return false };
    match settings.get(DEFAULT_CODEX_KEY) {
        None => true,
        Some(toml::Value::Boolean(enabled)) => *enabled,
        Some(value) => value.as_str().is_some_and(|s| s.eq_ignore_ascii_case("true")),
    }
}
#[cfg(windows)]
const PIPE_PREFIX: &str = r"\\.\pipe\devez-chrome-";

// Chrome is started here, not by puppeteer, so --enable-automation is never set; with
// AutomationControlled off, navigator.webdriver stays false over the debugging port.
// --test-type hides Chrome's warning about that flag, and the crash bubble would
// otherwise greet the next launch after Windows ended Chrome.
#[cfg(windows)]
const LAUNCH_ARGS: [&str; 7] = [
    // The first new_page opens the window with that session's own tab.
    "--no-startup-window",
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-blink-features=AutomationControlled",
    "--test-type",
    "--hide-crash-restore-bubble",
];

#[cfg(windows)]
const NO_DEBUGGING: &str = "Devez Vibe's Chrome window is open without its debugging connection: it was opened another way, or a Chrome policy blocks remote debugging. Ask the user to close every Devez Vibe Chrome window, then try again.";
const UNREACHABLE: &str = "Devez Vibe's main process didn't answer the request to open its Chrome window. Ask the user to restart Devez Vibe.";

struct Launcher {
    name: String,
    #[cfg(windows)]
    users: Mutex<Option<std::fs::File>>,
}

static LAUNCHER: OnceLock<Launcher> = OnceLock::new();
const NO_LAUNCHER: &str = "unavailable";

/// Without a tool call this long, the window closes; sign-ins stay on disk and the next
/// call opens it again.
const IDLE_CLOSE: Duration = Duration::from_secs(30 * 60);
#[cfg(windows)]
const WINDOW_CHECK: Duration = Duration::from_secs(5);

pub fn profile_dir() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("DevezVibe").join("chrome-profile"))
}

/// Last tool call of any session in any dvz, as a file time all of them can read.
fn activity_file(profile: &Path) -> PathBuf {
    profile.with_file_name("chrome-activity")
}

/// The browser process this profile's Chrome was started as, which owns its windows.
#[cfg_attr(not(windows), allow(dead_code))]
fn chrome_pid_file(profile: &Path) -> PathBuf {
    profile.with_file_name("chrome-pid")
}

fn mark_activity(profile: &Path, at: SystemTime) -> std::io::Result<()> {
    std::fs::OpenOptions::new().create(true).truncate(false).write(true).open(activity_file(profile))?
        .set_modified(at)
}

/// The `command` and `args` a session registers for its Chrome MCP server.
pub fn mcp_server() -> Option<Value> {
    if !cfg!(windows) {
        return None;
    }
    profile_dir()?;
    let exe = std::env::current_exe().ok()?;
    // A missing --launcher is reserved for an explicitly manual invocation.
    let pipe = LAUNCHER.get().map_or(NO_LAUNCHER, |launcher| launcher.name.as_str());
    Some(json!({"command": exe.to_string_lossy(), "args": [SUBCOMMAND, "--launcher", pipe]}))
}

/// A stale port may already belong to another browser. Check the complete endpoint
/// before both connecting and closing, and reject incomplete records.
fn debugging_endpoint(profile: &Path) -> Option<(u16, String)> {
    let record = std::fs::read_to_string(profile.join("DevToolsActivePort")).ok()?;
    let mut lines = record.lines();
    let port = lines.next()?.trim().parse::<u16>().ok()?;
    let path = lines.next()?.trim();
    let id = path.strip_prefix("/devtools/browser/")?;
    if port == 0 || id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    let version: Value = serde_json::from_str(&devtools_get(port, "/json/version")?).ok()?;
    (version["webSocketDebuggerUrl"].as_str()? == format!("ws://127.0.0.1:{port}{path}"))
        .then(|| (port, path.to_owned()))
}

fn chrome_running(profile: &Path) -> bool {
    debugging_endpoint(profile).is_some()
}

fn ensure_chrome(profile: &Path, _managed: bool) -> Result<(), String> {
    let _launching = lock_launch(profile).map_err(|e| e.to_string())?;
    #[cfg(windows)]
    if _managed && LAUNCHER.get().is_none_or(|launcher| launcher.users.lock().unwrap().is_none()) {
        return Err(UNREACHABLE.to_owned());
    }
    if !chrome_running(profile) {
        launch(profile)?;
    }
    mark_activity(profile, SystemTime::now()).map_err(|e| format!("Couldn't record Chrome activity: {e}"))
}

fn profile_lock_file(profile: &Path, name: &str) -> std::io::Result<std::fs::File> {
    let path = profile.with_file_name(name);
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)?; }
    std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
}

/// One gate per profile for launch, activity updates and both shutdown paths.
fn lock_launch(profile: &Path) -> std::io::Result<std::fs::File> {
    let gate = profile_lock_file(profile, "chrome-launch.lock")?;
    gate.lock()?;
    Ok(gate)
}

#[cfg(windows)]
fn launch(profile: &Path) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    use std::time::Instant;
    use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};

    let chrome = ["PROGRAMFILES", "PROGRAMFILES(X86)", "LOCALAPPDATA"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(|root| PathBuf::from(root).join(r"Google\Chrome\Application\chrome.exe"))
        .find(|path| path.is_file())
        .ok_or("Google Chrome is not installed, so Devez Vibe's Chrome window can't open.")?;
    std::fs::create_dir_all(profile).map_err(|error| format!("Couldn't create {}: {error}", profile.display()))?;
    // Chrome hands a second start on the same profile to the running one, which then
    // never opens a port: starting again would only add a window each time. A window the
    // user just closed still holds the profile while Chrome shuts down.
    let deadline = Instant::now() + Duration::from_secs(5);
    while profile_in_use(profile) {
        if Instant::now() >= deadline {
            return Err(NO_DEBUGGING.to_owned());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    // A port left by a Chrome that was ended would look ready before the new one writes.
    let _ = std::fs::remove_file(profile.join("DevToolsActivePort"));
    forget_window_placement(&profile.join("Default").join("Preferences"));
    let started = std::process::Command::new(chrome)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(LAUNCH_ARGS)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .map_err(|error| format!("Couldn't start Chrome: {error}"))?;
    let _ = std::fs::write(chrome_pid_file(profile), started.id().to_string());
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if chrome_running(profile) {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err(NO_DEBUGGING.to_owned())
}

#[cfg(not(windows))]
fn launch(_: &Path) -> Result<(), String> {
    Err("Devez Vibe's shared Chrome window is set up on Windows only.".to_owned())
}

/// Chrome holds its profile's lockfile open while it runs; one an ended Chrome left can
/// be deleted.
#[cfg(windows)]
fn profile_in_use(profile: &Path) -> bool {
    matches!(std::fs::remove_file(profile.join("lockfile")), Err(error) if error.kind() != std::io::ErrorKind::NotFound)
}

/// A window an agent resized past the screen reopened at that size; without the saved
/// placement, Chrome fits the new window to the screen itself.
#[cfg_attr(not(windows), allow(dead_code))]
fn forget_window_placement(preferences: &Path) {
    let Ok(text) = std::fs::read_to_string(preferences) else { return };
    let Ok(mut settings) = serde_json::from_str::<Value>(&text) else { return };
    let forgot = settings.get_mut("browser").and_then(Value::as_object_mut)
        .and_then(|browser| browser.remove("window_placement")).is_some();
    let written = preferences.with_extension("devez");
    if forgot && std::fs::write(&written, settings.to_string()).is_ok() {
        let _ = std::fs::rename(&written, preferences);
    }
}

/// Starts the pipe a session's `chrome-mcp` asks to start Chrome through. Only the dvz
/// main process runs this; it is not in any backend job.
#[cfg(windows)]
pub fn serve_launcher() -> Result<(), String> {
    use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

    let profile = profile_dir().ok_or("LOCALAPPDATA is not set.")?;
    let users = register_user(&profile).map_err(|error| error.to_string())?;
    let name = format!("{PIPE_PREFIX}{}", std::process::id());
    serve(&name, || ensure_chrome(&profile_dir().ok_or("LOCALAPPDATA is not set.")?, true))
        .map_err(|error| error.to_string())?;
    LAUNCHER.set(Launcher { name, users: Mutex::new(Some(users)) }).map_err(|_| UNREACHABLE)?;
    unsafe { SetConsoleCtrlHandler(Some(on_console_end), 1) };
    tokio::spawn(async move {
        let mut checks = tokio::time::interval(WINDOW_CHECK);
        checks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            checks.tick().await;
            if !profile.join("lockfile").exists() { continue; }
            let profile = profile.clone();
            let _ = tokio::task::spawn_blocking(move || close_if_idle(&profile)).await;
        }
    });
    Ok(())
}

#[cfg(windows)]
fn foreground_input_age(profile: &Path) -> Option<Duration> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    let mut foreground = 0;
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut foreground) };
    let started_as = std::fs::read_to_string(chrome_pid_file(profile)).ok()?.trim().parse::<u32>().ok()?;
    if foreground == 0 || foreground != started_as { return None; }
    let mut input = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, dwTime: 0 };
    if unsafe { GetLastInputInfo(&mut input) } == 0 { return None; }
    Some(Duration::from_millis(u64::from(unsafe { GetTickCount() }.wrapping_sub(input.dwTime))))
}

// Keep the input time when focus moves away. Stamping the poll time instead gave
// an unattended foreground window almost a second idle period.
#[cfg(windows)]
fn idle_expired(profile: &Path, now: SystemTime, input_age: Option<Duration>) -> bool {
    let previous = std::fs::metadata(activity_file(profile)).and_then(|file| file.modified()).ok();
    let Some(idle) = previous.and_then(|marked| now.duration_since(marked).ok()) else {
        return mark_activity(profile, now).is_err() && input_age.is_none_or(|age| age >= IDLE_CLOSE);
    };
    if let Some(age) = input_age.filter(|age| *age < idle) {
        let _ = mark_activity(profile, now - age);
        return age >= IDLE_CLOSE;
    }
    idle >= IDLE_CLOSE
}

#[cfg(windows)]
fn close_if_idle(profile: &Path) {
    let Ok(_gate) = lock_launch(profile) else { return };
    let Some((port, path)) = debugging_endpoint(profile) else { return };
    let now = SystemTime::now();
    if idle_expired(profile, now, foreground_input_age(profile)) {
        close_chrome(profile, false);
    } else if std::fs::metadata(activity_file(profile)).and_then(|m| m.modified()).ok()
        .and_then(|at| now.duration_since(at).ok()).is_some_and(|age| age >= WINDOW_CHECK)
        && page_ids(port).is_some_and(|ids| ids.is_empty())
    {
        // Allow the MCP time to create its first tab before treating an empty
        // browser as one whose last window was closed by the user.
        request_close(port, &path, BROWSER_CLOSE);
        wait_for_exit(profile);
    }
}

/// Closing the terminal window ends dvz without returning from its run loop, so the
/// shared Chrome is closed here; returning 0 lets Windows end dvz as before.
#[cfg(windows)]
unsafe extern "system" fn on_console_end(event: u32) -> i32 {
    use windows_sys::Win32::System::Console::{CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT};
    if matches!(event, CTRL_CLOSE_EVENT | CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT) {
        close_when_last();
    }
    0
}

#[cfg(not(windows))]
pub fn serve_launcher() -> Result<(), String> { Ok(()) }

#[cfg(windows)]
fn serve(name: &str, start: fn() -> Result<(), String>) -> std::io::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    use tokio::net::windows::named_pipe::ServerOptions;

    let mut server = ServerOptions::new().first_pipe_instance(true).create(name)?;
    let name = name.to_owned();
    tokio::spawn(async move {
        loop {
            let connected = server.connect().await.is_ok();
            // A client that left at once fails the connect; the pipe carries on regardless.
            let Ok(next) = ServerOptions::new().create(&name) else { return };
            let client = std::mem::replace(&mut server, next);
            if !connected {
                continue;
            }
            tokio::spawn(async move {
                let mut client = tokio::io::BufReader::new(client);
                let mut request = String::new();
                if client.read_line(&mut request).await.is_err() || request.trim() != "launch" {
                    return;
                }
                let reply = match tokio::task::spawn_blocking(start).await {
                    Ok(Ok(())) => "ok".to_owned(),
                    Ok(Err(error)) => error,
                    Err(error) => error.to_string(),
                };
                let _ = client.get_mut().write_all(format!("{}\n", reply.replace('\n', " ")).as_bytes()).await;
            });
        }
    });
    Ok(())
}

/// Each main process holds a shared lock. Windows also releases it on a crash.
#[cfg(windows)]
fn register_user(profile: &Path) -> std::io::Result<std::fs::File> {
    let users = profile_lock_file(profile, "chrome-users.lock")?;
    users.lock_shared()?;
    Ok(users)
}

// Serialize the release and last-user check. Pipe enumeration missed simultaneous exits.
#[cfg(windows)]
fn unregister_user(profile: &Path, registration: &Mutex<Option<std::fs::File>>) {
    let Ok(_gate) = lock_launch(profile) else { return };
    let Some(users) = registration.lock().unwrap().take() else { return };
    if users.unlock().is_ok() && users.try_lock().is_ok() {
        close_chrome(profile, true);
    }
}

#[cfg(windows)]
pub fn close_when_last() {
    if let (Some(launcher), Some(profile)) = (LAUNCHER.get(), profile_dir()) {
        unregister_user(&profile, &launcher.users);
    }
}

#[cfg(not(windows))]
pub fn close_when_last() {}

#[cfg(windows)]
fn page_ids(port: u16) -> Option<Vec<String>> {
    let targets: Vec<Value> = serde_json::from_str(&devtools_get(port, "/json/list")?).ok()?;
    targets.iter().filter(|target| target["type"] == "page")
        .map(|target| target["id"].as_str().filter(|id| !id.is_empty()
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).map(str::to_owned)).collect()
}

#[cfg(windows)]
const BROWSER_CLOSE: &[u8] = br#"{"id":1,"method":"Browser.close"}"#;

// /json/close discards edits without running beforeunload. Page.close lets
// Chrome ask the user, and only an empty browser may be shut down afterwards.
#[cfg(windows)]
fn close_chrome(profile: &Path, last_user: bool) {
    let Some((port, path)) = debugging_endpoint(profile) else { return };
    let Some(pages) = page_ids(port) else { return };
    for id in pages {
        request_close(port, &format!("/devtools/page/{id}"), br#"{"id":1,"method":"Page.close"}"#);
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while let Some(ids) = page_ids(port) {
        if ids.is_empty() {
            request_close(port, &path, BROWSER_CLOSE);
            wait_for_exit(profile);
            return;
        }
        if std::time::Instant::now() >= deadline {
            // Don't repeat a cancelled close at every five-second check.
            let _ = mark_activity(profile, SystemTime::now());
            eprintln!("{}", crate::language::tr(
                "공유 크롬에 열린 탭이 남았습니다. 작업을 저장하고 크롬의 종료 확인창을 확인하세요.",
                "Shared Chrome still has open tabs. Save your work and check Chrome for a confirmation dialog.",
            ));
            if last_user && let Ok(exe) = std::env::current_exe() {
                // The main console can exit while the user is still deciding.
                let mut child = std::process::Command::new(exe);
                crate::child_process::isolate_launcher(&mut child);
                if let Err(error) = child.args(["chrome-cleanup", &path])
                    .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
                {
                    eprintln!("{} {error}", crate::language::tr(
                        "크롬 자동 종료를 시작하지 못했습니다. 저장 후 크롬을 직접 종료하세요.",
                        "Couldn't schedule Chrome cleanup. Quit Chrome after saving.",
                    ));
                }
            }
            return;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Never close a page or answer its dialog. Only retire this exact browser
/// once empty. A new dvz takes over monitoring when it registers.
#[cfg(windows)]
pub fn finish_after_confirmation(browser: &str) {
    let Some(profile) = profile_dir() else { return };
    loop {
        std::thread::sleep(WINDOW_CHECK);
        let Ok(_gate) = lock_launch(&profile) else { return };
        let Ok(users) = profile_lock_file(&profile, "chrome-users.lock") else { return };
        if users.try_lock().is_err() { return; }
        let Some((port, path)) = debugging_endpoint(&profile) else { return };
        if browser != path { return; }
        if page_ids(port).is_some_and(|ids| ids.is_empty()) {
            request_close(port, &path, BROWSER_CLOSE);
            wait_for_exit(&profile);
            return;
        }
    }
}

#[cfg(windows)]
fn wait_for_exit(profile: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::time::Instant::now() < deadline && chrome_running(profile) {
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// --no-startup-window keeps Chrome and its port alive after the last tab.
#[cfg(windows)]
fn request_close(port: u16, path: &str, message: &[u8]) {
    use std::ptr::{null, null_mut};
    use windows_sys::{Win32::Networking::WinHttp::*, core::w};

    struct Handle(*mut std::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() { unsafe { WinHttpCloseHandle(self.0) }; }
        }
    }

    let path: Vec<_> = path.encode_utf16().chain([0]).collect();
    let redirects = WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
    unsafe {
        let session = Handle(WinHttpOpen(null(), WINHTTP_ACCESS_TYPE_NO_PROXY, null(), null(), 0));
        if session.0.is_null() || WinHttpSetTimeouts(session.0, 500, 500, 1000, 1000) == 0 { return; }
        let connection = Handle(WinHttpConnect(session.0, w!("127.0.0.1"), port, 0));
        if connection.0.is_null() { return; }
        let request = Handle(WinHttpOpenRequest(connection.0, w!("GET"), path.as_ptr(), null(), null(), null(), 0));
        if request.0.is_null()
            || WinHttpSetOption(request.0, WINHTTP_OPTION_REDIRECT_POLICY, std::ptr::from_ref(&redirects).cast(), size_of::<u32>() as u32) == 0
            || WinHttpSetOption(request.0, WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, null(), 0) == 0
            || WinHttpSendRequest(request.0, null(), 0, null(), 0, 0, 0) == 0
            || WinHttpReceiveResponse(request.0, null_mut()) == 0
        { return; }
        let socket = Handle(WinHttpWebSocketCompleteUpgrade(request.0, 0));
        // Dropping the handle immediately after Send can discard Browser.close.
        let timeout = 1000u32;
        if !socket.0.is_null()
            && WinHttpSetOption(socket.0, WINHTTP_OPTION_WEB_SOCKET_CLOSE_TIMEOUT,
                std::ptr::from_ref(&timeout).cast(), size_of::<u32>() as u32) != 0
            && WinHttpWebSocketSend(socket.0, WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE,
                message.as_ptr().cast(), message.len() as u32) == 0
        {
            WinHttpWebSocketClose(socket.0, WINHTTP_WEB_SOCKET_SUCCESS_CLOSE_STATUS as u16, null(), 0);
        }
    }
}

/// One GET to Chrome's debugging port, without an async runtime: the console handler
/// runs on a thread of its own.
#[cfg_attr(not(windows), allow(dead_code))]
fn devtools_get(port: u16, path: &str) -> Option<String> {
    let address = (std::net::Ipv4Addr::LOCALHOST, port).into();
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_millis(300)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(stream, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").ok()?;
    let mut reader = BufReader::new(stream.take(16 * 1024 * 1024));
    let mut status = String::new();
    reader.read_line(&mut status).ok()?;
    if !status.starts_with("HTTP/1.1 200") {
        return None;
    }
    let mut length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header).ok()?;
        let header = header.trim_end().to_ascii_lowercase();
        if header.is_empty() {
            break;
        }
        if let Some(value) = header.strip_prefix("content-length:") {
            length = value.trim().parse().ok()?;
        }
    }
    if length > 16 * 1024 * 1024 { return None; }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).ok()?;
    String::from_utf8(body).ok()
}

/// The main process's answer, or `None` when its pipe can't be reached.
fn request_launch(pipe: &str) -> Option<Result<(), String>> {
    let mut connection = (0..10).find_map(|attempt| {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(100));
        }
        std::fs::OpenOptions::new().read(true).write(true).open(pipe).ok()
    })?;
    connection.write_all(b"launch\n").ok()?;
    let mut reply = String::new();
    BufReader::new(connection).read_line(&mut reply).ok()?;
    Some(match reply.trim() {
        "ok" => Ok(()),
        error => Err(error.to_owned()),
    })
}

fn ensure_browser(profile: &Path, launcher: Option<&str>) -> Result<(), String> {
    match launcher {
        // Started here, Chrome would end with this session's job and close the tabs of
        // every other session, so a main process that can't be reached is an error.
        Some(NO_LAUNCHER) => Err(UNREACHABLE.to_owned()),
        Some(pipe) => request_launch(pipe).unwrap_or_else(|| Err(UNREACHABLE.to_owned())),
        // Run by hand: Chrome then ends with this process tree.
        None => ensure_chrome(profile, false),
    }
}

/// A tool call's id, and whether it needs the shared window. Local files don't unless the
/// agent shows one with `background: false`: the adapter (chrome-mcp.mjs) opens them in a
/// headless Chrome and numbers its tabs below 2^32.
fn tool_call(line: &[u8]) -> Option<(Value, bool)> {
    let message: Value = serde_json::from_slice(line).ok()?;
    if message["method"] != "tools/call" {
        return None;
    }
    let (name, arguments) = (&message["params"]["name"], &message["params"]["arguments"]);
    let headless = match arguments["pageId"].as_u64() {
        Some(page) => page < 1 << 32,
        None => name == "new_page" && arguments["background"] != false
            && arguments["url"].as_str().is_some_and(is_local_file),
    };
    Some((message["id"].clone(), !headless))
}

/// Chrome also takes a bare drive path for a file.
fn is_local_file(url: &str) -> bool {
    url.trim_start().split_once(':').is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("file") || matches!(scheme.as_bytes(), [drive] if drive.is_ascii_alphabetic())
    })
}

fn start_server(profile: &Path) -> std::io::Result<Child> {
    let exe = std::env::current_exe()?;
    let root = exe.parent().and_then(Path::parent)
        .ok_or_else(|| std::io::Error::other("Missing Devez Vibe package directory"))?;
    let adapter = if root.file_name().is_some_and(|name| name == "target") {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("npm/bridge/chrome-mcp.mjs")
    } else {
        root.join("bridge/chrome-mcp.mjs")
    };
    if !adapter.is_file() {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, adapter.display().to_string()));
    }
    let mut missing = None;
    // npm installs npx.cmd; Volta and Scoop install an npx.exe shim instead.
    for npx in if cfg!(windows) { &["npx.cmd", "npx"][..] } else { &["npx"][..] } {
        match std::process::Command::new(npx)
            // 고정 버전은 캐시부터 찾고, 캐시가 비어도 긴 npm 재시도 간격이 첫 질문을 막지 않게 한다.
            .args(["--yes", "--prefer-offline", "--fetch-retry-mintimeout=500",
                "--fetch-retry-maxtimeout=1500", "--package", MCP_PACKAGE, "--", "node"])
            .arg(&adapter)
            .args(["--autoConnect", "--pageIdRouting"])
            .arg(format!("--userDataDir={}", profile.display()))
            .args(["--no-usage-statistics", "--no-performance-crux"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => missing = Some(error),
            started => return started,
        }
    }
    Err(missing.unwrap_or_else(|| std::io::ErrorKind::NotFound.into()))
}

/// `dvz chrome-mcp`: relays one MCP client to chrome-devtools-mcp, connected to the
/// shared Chrome, and starts that Chrome before a tool call needs it.
pub fn run_mcp(launcher: Option<&str>) -> i32 {
    if launcher == Some(NO_LAUNCHER) {
        eprintln!("{UNREACHABLE}");
        return 1;
    }
    let Some(profile) = profile_dir() else {
        eprintln!("LOCALAPPDATA is not set.");
        return 1;
    };
    // A manually started relay has no parent watching for the last window.
    let standalone = launcher.is_none();
    if standalone && let Err(error) = serve_launcher() {
        eprintln!("Couldn't start the shared Chrome launcher: {error}");
        return 1;
    }
    let _ = std::fs::create_dir_all(&profile);
    let server = match start_server(&profile) {
        Ok(server) => server,
        Err(error) => {
            eprintln!("Couldn't start {MCP_PACKAGE}: {error}");
            return 1;
        }
    };
    let launcher = launcher.map(str::to_owned);
    let default_codex = std::env::var(DEFAULT_CODEX_ENV).as_deref() == Ok("1");
    let code = relay(server, BufReader::new(std::io::stdin()), std::io::stdout(), move |needs_window| {
        // Codex caches tool lists. A switch to off must also stop calls on an
        // already connected relay, without disabling Claude or user registrations.
        if default_codex && !default_codex_enabled() {
            return Err("Devez Vibe's default Chrome server is disabled in /mcp.".to_owned());
        }
        if needs_window { ensure_browser(&profile, launcher.as_deref()) } else { Ok(()) }
    });
    if standalone { close_when_last(); }
    code
}

/// Copies the client's lines to the server, starting Chrome before a tool call, and the
/// server's lines back. Returns when the server's output ends, so a server that fails or
/// exits ends this process too instead of leaving the client waiting for replies.
fn relay(
    mut server: Child,
    input: impl BufRead + Send + 'static,
    output: impl Write + Send + 'static,
    ensure: impl Fn(bool) -> Result<(), String> + Send + 'static,
) -> i32 {
    // One writer at a time, so an error answered here never splits a server line.
    let output = Arc::new(Mutex::new(output));
    let mut to_server = server.stdin.take().expect("piped stdin");
    let replies = Arc::clone(&output);
    // The client side has its own thread: its read can block for as long as the client
    // stays quiet, and must not keep this process alive once the server is gone.
    std::thread::spawn(move || {
        let mut input = input;
        let mut line = Vec::new();
        while matches!(input.read_until(b'\n', &mut line), Ok(read) if read > 0) {
            if let Some((id, needs_window)) = tool_call(&line)
                && let Err(error) = ensure(needs_window)
            {
                eprintln!("{error}");
                let reply = json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32603, "message": error}});
                let mut out = replies.lock().unwrap_or_else(|error| error.into_inner());
                let _ = writeln!(out, "{reply}").and_then(|()| out.flush());
            } else if to_server.write_all(&line).and_then(|()| to_server.flush()).is_err() {
                break;
            }
            line.clear();
        }
        // Dropping the server's input lets it finish, which then ends its output.
    });
    let mut from_server = BufReader::new(server.stdout.take().expect("piped stdout"));
    let mut line = Vec::new();
    while matches!(from_server.read_until(b'\n', &mut line), Ok(read) if read > 0) {
        let mut out = output.lock().unwrap_or_else(|error| error.into_inner());
        if out.write_all(&line).and_then(|()| out.flush()).is_err() {
            // The client is gone.
            let _ = server.kill();
            break;
        }
        line.clear();
    }
    server.wait().ok().and_then(|status| status.code()).unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_tool_calls_wait_for_chrome() {
        assert_eq!(tool_call(br#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{}}"#), Some((json!(7), true)));
        assert_eq!(tool_call(br#"{"jsonrpc":"2.0","id":"a","method":"tools/call"}"#), Some((json!("a"), true)));
        for line in [&br#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#[..], b"{\"method\":\"notifications/initialized\"}", b"not json"] {
            assert_eq!(tool_call(line), None);
        }
    }

    #[test]
    fn local_files_leave_the_shared_window_closed() {
        let needs_window = |name: &str, arguments: Value| {
            let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
            tool_call(line.to_string().as_bytes()).unwrap().1
        };
        for url in ["file:///C:/문서/a.html", "FILE:///C:/a.html", " file:///C:/a.html", r"C:\문서\a.html", "d:/a.html", "C:a.html"] {
            assert!(!needs_window("new_page", json!({"url": url})), "{url}");
            assert!(!needs_window("new_page", json!({"url": url, "background": true})), "{url}");
            // How an agent shows the user a finished file.
            assert!(needs_window("new_page", json!({"url": url, "background": false})), "{url}");
        }
        for url in ["https://example.com/?next=file:///C:/a.html", "http://localhost:3000", "about:blank", "파일", "file", ""] {
            assert!(needs_window("new_page", json!({"url": url})), "{url}");
        }
        // The adapter's numbers: headless tabs below 2^32, tabs of the shared window above.
        assert!(!needs_window("click", json!({"pageId": 1, "uid": "1_2"})));
        assert!(!needs_window("navigate_page", json!({"pageId": u32::MAX, "url": "http://localhost:3000"})));
        assert!(needs_window("navigate_page", json!({"pageId": 1u64 << 32, "url": "file:///C:/a.html"})));
        assert!(needs_window("list_pages", json!({})));
    }

    #[test]
    fn a_tcp_listener_alone_is_not_our_chrome() {
        let profile = std::env::temp_dir().join(format!("devez-chrome-port-{}", std::process::id()));
        std::fs::create_dir_all(&profile).unwrap();
        assert!(!chrome_running(&profile));
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::fs::write(profile.join("DevToolsActivePort"), format!("{port}\n/devtools/browser/id\n")).unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\n\r\n");
        });
        assert!(!chrome_running(&profile));
        server.join().unwrap();
        assert!(!chrome_running(&profile));
        std::fs::write(profile.join("DevToolsActivePort"), "not a port").unwrap();
        assert!(!chrome_running(&profile));
        std::fs::remove_dir_all(&profile).unwrap();
    }

    #[test]
    fn only_the_saved_window_placement_is_forgotten() {
        let folder = std::env::temp_dir().join(format!("devez-chrome-placement-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let preferences = folder.join("Preferences");
        std::fs::write(&preferences, r#"{"browser":{"window_placement":{"bottom":4000},"has_seen_welcome_page":true},"profile":{"name":"x"}}"#).unwrap();
        forget_window_placement(&preferences);
        let kept: Value = serde_json::from_str(&std::fs::read_to_string(&preferences).unwrap()).unwrap();
        assert_eq!(kept, json!({"browser": {"has_seen_welcome_page": true}, "profile": {"name": "x"}}));
        // Unreadable settings are left for Chrome itself.
        std::fs::write(&preferences, "{broken").unwrap();
        forget_window_placement(&preferences);
        assert_eq!(std::fs::read_to_string(&preferences).unwrap(), "{broken");
        forget_window_placement(&folder.join("missing"));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(windows)]
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    #[cfg(windows)]
    impl Write for Captured {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[cfg(windows)]
    fn fake_server(command: &str, args: &[&str]) -> Child {
        std::process::Command::new(command).args(args)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap()
    }

    #[cfg(windows)]
    #[test]
    fn the_relay_ends_with_its_server_while_the_client_waits() {
        // The client keeps its side open and silent, as Codex and Claude Code do.
        let (input, _client) = std::io::pipe().unwrap();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let code = relay(fake_server("cmd.exe", &["/d", "/c", "exit 3"]), BufReader::new(input), Captured::default(), |_| Ok(()));
            let _ = done.send(code);
        });
        assert_eq!(finished.recv_timeout(Duration::from_secs(10)), Ok(3));
    }

    #[cfg(windows)]
    #[test]
    fn a_tool_call_chrome_cannot_serve_is_answered_and_the_rest_is_relayed() {
        let (input, mut client) = std::io::pipe().unwrap();
        let captured = Captured::default();
        let output = captured.clone();
        let relayed = std::thread::spawn(move || {
            // findstr copies every line it reads back, as a server answering it would.
            relay(fake_server("findstr", &["^"]), BufReader::new(input), output, |_| Err("no chrome".to_owned()))
        });
        writeln!(client, r#"{{"jsonrpc":"2.0","id":2,"method":"tools/call","params":{{"name":"list_pages"}}}}"#).unwrap();
        writeln!(client, r#"{{"jsonrpc":"2.0","id":3,"method":"tools/list"}}"#).unwrap();
        drop(client);
        assert_eq!(relayed.join().unwrap(), 0);
        let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        let lines: Vec<Value> = text.lines().map(|line| serde_json::from_str(line).unwrap()).collect();
        assert_eq!(lines.len(), 2, "{text}");
        assert!(lines.contains(&json!({"jsonrpc": "2.0", "id": 2, "error": {"code": -32603, "message": "no chrome"}})));
        assert!(lines.contains(&json!({"jsonrpc": "2.0", "id": 3, "method": "tools/list"})));
    }

    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    async fn the_main_process_answers_a_launch_request() {
        fn started() -> Result<(), String> { Ok(()) }
        fn failed() -> Result<(), String> { Err("no chrome\nhere".to_owned()) }
        for (start, expected) in [(started as fn() -> Result<(), String>, Ok(())), (failed, Err("no chrome here".to_owned()))] {
            let name = format!(r"\\.\pipe\devez-chrome-test-{}-{}", std::process::id(), expected.is_ok());
            serve(&name, start).unwrap();
            // A client that leaves at once does not stop the pipe for the next ones.
            drop(std::fs::OpenOptions::new().read(true).write(true).open(&name).unwrap());
            // Two sessions at once each get their own answer.
            let (first, second) = tokio::join!(
                tokio::task::spawn_blocking({ let name = name.clone(); move || request_launch(&name) }),
                tokio::task::spawn_blocking({ let name = name.clone(); move || request_launch(&name) }),
            );
            assert_eq!(first.unwrap(), Some(expected.clone()));
            assert_eq!(second.unwrap(), Some(expected));
        }
        assert_eq!(tokio::task::spawn_blocking(|| request_launch(r"\\.\pipe\devez-chrome-missing")).await.unwrap(), None);
        let name = format!(r"\\.\pipe\devez-chrome-test-busy-{}", std::process::id());
        serve(&name, started).unwrap();
        assert!(serve(&name, failed).is_err());
        assert_eq!(mcp_server().unwrap()["args"], json!([SUBCOMMAND, "--launcher", NO_LAUNCHER]));
        assert_eq!(run_mcp(Some(NO_LAUNCHER)), 1);
        assert_eq!(ensure_browser(Path::new("not-used"), Some(NO_LAUNCHER)), Err(UNREACHABLE.to_owned()));
    }

    /// A debugging port that answers as Chrome would and records the paths it was asked
    /// for; it stops listening once a page is closed, as Chrome exits.
    #[cfg(windows)]
    fn fake_chrome(profile: &Path, recorded: &str) -> Arc<Mutex<Vec<String>>> {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let requested = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&requested);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let path = line.split_whitespace().nth(1).unwrap_or_default().to_owned();
                if path.is_empty() {
                    continue;
                }
                // Unread request bytes make Windows reset the socket instead of closing it.
                let mut header = String::new();
                while reader.read_line(&mut header).is_ok_and(|read| read > 0) && header.trim_end() != "" {
                    header.clear();
                }
                let body = match path.as_str() {
                    "/json/version" => json!({"webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/browser/ours")}).to_string(),
                    "/json/list" => json!([{"type": "page", "id": "P1"}, {"type": "service_worker", "id": "S1"}, {"type": "page", "id": "P2"}]).to_string(),
                    _ => "Target is closing".to_owned(),
                };
                let closed = path == "/devtools/page/P2";
                seen.lock().unwrap().push(path);
                let mut stream = stream;
                let _ = write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
                if closed {
                    break;
                }
            }
        });
        std::fs::create_dir_all(profile).unwrap();
        std::fs::write(profile.join("DevToolsActivePort"), format!("{port}\n{recorded}\n")).unwrap();
        requested
    }

    #[cfg(windows)]
    const CLOSED: [&str; 4] = ["/json/version", "/json/list", "/devtools/page/P1", "/devtools/page/P2"];

    #[cfg(windows)]
    #[test]
    fn only_this_profiles_chrome_is_closed() {
        for (recorded, closes) in [("/devtools/browser/ours", true), ("/devtools/browser/gone", false),
            ("", false), ("   ", false), ("/devtools/browser/", false), ("ours", false), ("/devtools/browser/urs", false)] {
            let profile = std::env::temp_dir().join(format!("devez-chrome-close-{}-{closes}", std::process::id())).join("chrome-profile");
            let requested = fake_chrome(&profile, recorded);
            assert_eq!(chrome_running(&profile), closes, "{recorded:?}");
            close_chrome(&profile, false);
            let paths = requested.lock().unwrap();
            if closes {
                assert!(paths.ends_with(&CLOSED.map(String::from)), "{paths:?}");
            } else {
                assert!(paths.iter().all(|p| p == "/json/version"), "{paths:?}");
            }
            std::fs::remove_dir_all(profile.parent().unwrap()).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn the_window_closes_only_after_half_an_hour_without_a_tool_call() {
        let folder = std::env::temp_dir().join(format!("devez-chrome-idle-{}", std::process::id()));
        let profile = folder.join("chrome-profile");
        let ago = |minutes: u64| SystemTime::now() - Duration::from_secs(minutes * 60);
        for (marked, closes) in [(None, false), (Some(ago(5)), false), (Some(ago(31)), true)] {
            let requested = fake_chrome(&profile, "/devtools/browser/ours");
            let _ = std::fs::remove_file(activity_file(&profile));
            if let Some(marked) = marked {
                mark_activity(&profile, marked).unwrap();
            }
            close_if_idle(&profile);
            let paths = requested.lock().unwrap();
            assert_eq!(paths.ends_with(&CLOSED.map(String::from)), closes, "{marked:?} {paths:?}");
            // A Chrome with no record yet starts its idle time now.
            assert!(activity_file(&profile).exists());
        }
        let last_input = SystemTime::UNIX_EPOCH + Duration::from_secs(2_000_000_000);
        mark_activity(&profile, last_input - IDLE_CLOSE).unwrap();
        for minute in 1..=30 {
            let elapsed = Duration::from_secs(minute * 60);
            assert_eq!(idle_expired(&profile, last_input + elapsed, Some(elapsed)), minute == 30);
        }
        assert!(idle_expired(&profile, last_input + IDLE_CLOSE, None));
        mark_activity(&profile, last_input + Duration::from_secs(60)).unwrap();
        assert!(!idle_expired(&profile, last_input + IDLE_CLOSE, Some(IDLE_CLOSE)));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn simultaneous_exits_close_only_the_last_users_window() {
        let folder = std::env::temp_dir().join(format!("devez-last-{}", std::process::id()));
        let profile = folder.join("chrome-profile");
        let requested = fake_chrome(&profile, "/devtools/browser/ours");
        let register = || Mutex::new(Some(register_user(&profile).unwrap()));
        let (first, second, third) = (register(), register(), register());
        unregister_user(&profile, &first);
        assert!(requested.lock().unwrap().is_empty());
        std::thread::scope(|scope| {
            scope.spawn(|| unregister_user(&profile, &second));
            scope.spawn(|| unregister_user(&profile, &third));
        });
        assert_eq!(*requested.lock().unwrap(), CLOSED);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_call_waits_for_the_idle_check_before_marking_activity() {
        let folder = std::env::temp_dir().join(format!("devez-activity-{}", std::process::id()));
        let profile = folder.join("chrome-profile");
        let requested = fake_chrome(&profile, "/devtools/browser/ours");
        let gate = lock_launch(&profile).unwrap();
        std::thread::scope(|scope| {
            let call = scope.spawn(|| ensure_browser(&profile, None));
            std::thread::sleep(Duration::from_millis(100));
            assert!(requested.lock().unwrap().is_empty());
            assert!(!activity_file(&profile).exists());
            drop(gate);
            call.join().unwrap().unwrap();
        });
        assert!(activity_file(&profile).is_file());
        close_if_idle(&profile);
        assert!(chrome_running(&profile));
        close_chrome(&profile, false);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn only_work_tabs_open_at_startup() {
        assert!(LAUNCH_ARGS.contains(&"--no-startup-window"));
        assert!(LAUNCH_ARGS.iter().all(|arg| arg.starts_with("--")));
    }

    /// Runs alone: it points LOCALAPPDATA at a temporary folder for this process.
    #[cfg(windows)]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "실제 Chrome을 띄워 세션 작업 개체를 닫은 뒤에도 공유 창이 남고, 마지막 dvz 종료 때 닫히는지 확인"]
    async fn live_shared_chrome_outlives_the_session_that_started_it() {
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::JobObjects::{AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject};

        let npm_cache = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap()).join("npm-cache");
        let root = std::env::temp_dir().join(format!("devez-shared-chrome-{}", std::process::id()));
        unsafe {
            std::env::set_var("LOCALAPPDATA", &root);
            std::env::set_var("npm_config_cache", &npm_cache);
        }
        let profile = profile_dir().unwrap();
        // As in the dvz main process: sessions get the launcher pipe in their arguments.
        serve_launcher().unwrap();
        let registered = mcp_server().unwrap();
        let args: Vec<String> = serde_json::from_value(registered["args"].clone()).unwrap();
        assert_eq!(args[..2], [SUBCOMMAND.to_owned(), "--launcher".to_owned()]);
        // The test binary is not dvz itself; the built dvz.exe sits beside its folder.
        let dvz = std::env::current_exe().unwrap().parent().unwrap().parent().unwrap().join("dvz.exe");
        let session = move |job: bool, page: &str| {
            let mut child = std::process::Command::new(&dvz).args(&args)
                .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().unwrap();
            let job = job.then(|| unsafe {
                let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                SetInformationJobObject(job, JobObjectExtendedLimitInformation, std::ptr::from_ref(&limits).cast(),
                    size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32);
                assert_ne!(AssignProcessToJobObject(job, child.as_raw_handle() as _), 0);
                job as usize
            });
            let mut input = child.stdin.take().unwrap();
            let mut output = BufReader::new(child.stdout.take().unwrap());
            for message in [
                json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}}),
                json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
                json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                    "name": "new_page", "arguments": {"url":format!("data:text/html,<title>{page}</title>")}}}),
            ] {
                writeln!(input, "{message}").unwrap();
            }
            let pages = loop {
                let mut line = String::new();
                assert!(output.read_line(&mut line).unwrap() > 0, "chrome-mcp ended");
                let reply: Value = serde_json::from_str(&line).unwrap();
                if reply["id"] == 2 { break reply["result"]["content"][0]["text"].as_str().unwrap_or_default().to_owned(); }
            };
            (child, input, job, pages)
        };
        let (mut first, _input, job, pages) = tokio::task::spawn_blocking({ let session = session.clone(); move || session(true, "first-work") }).await.unwrap();
        assert!(pages.contains("first-work"), "{pages}");
        let endpoint = debugging_endpoint(&profile).unwrap();
        assert_eq!(page_ids(endpoint.0).unwrap().len(), 1, "{pages}");
        assert!(profile_in_use(&profile));
        // Closing the session's job ends chrome-mcp, but not the Chrome the main process started.
        unsafe { CloseHandle(job.unwrap() as _) };
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(first.try_wait().unwrap().is_some(), "the job ended chrome-mcp");
        assert!(chrome_running(&profile));
        let (mut second, second_input, _, pages) = tokio::task::spawn_blocking({ let session = session.clone(); move || session(false, "second-work") }).await.unwrap();
        assert!(pages.contains("first-work") && pages.contains("second-work"), "{pages}");
        assert_eq!(debugging_endpoint(&profile).as_ref(), Some(&endpoint));
        assert_eq!(page_ids(endpoint.0).unwrap().len(), 2, "{pages}");
        drop(second_input);
        let _ = second.wait();
        // Recent activity keeps the window; half an hour without a tool call closes it,
        // here with nobody working in it.
        std::fs::write(chrome_pid_file(&profile), "0").unwrap();
        close_if_idle(&profile);
        let kept = chrome_running(&profile);
        std::fs::OpenOptions::new().write(true).open(activity_file(&profile)).unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(31 * 60)).unwrap();
        close_if_idle(&profile);
        let idle_closed = !chrome_running(&profile);
        // The next tool call opens it again.
        let (mut third, third_input, _, pages) = tokio::task::spawn_blocking({ let session = session.clone(); move || session(false, "reopened-work") }).await.unwrap();
        assert!(pages.contains("reopened-work"), "{pages}");
        let port = debugging_endpoint(&profile).unwrap().0;
        let ids = page_ids(port).unwrap();
        assert_eq!(ids.len(), 1, "{pages}");
        drop(third_input);
        let _ = third.wait();
        // Closing the last work tab must also retire a now-windowless browser.
        devtools_get(port, &format!("/json/close/{}", ids[0])).unwrap();
        let deadline = std::time::Instant::now() + WINDOW_CHECK * 3;
        while chrome_running(&profile) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        let window_closed = !chrome_running(&profile);
        let (mut fourth, fourth_input, _, pages) = tokio::task::spawn_blocking(move || session(false, "last-work")).await.unwrap();
        assert!(pages.contains("last-work"), "{pages}");
        assert_eq!(page_ids(debugging_endpoint(&profile).unwrap().0).unwrap().len(), 1, "{pages}");
        drop(fourth_input);
        let _ = fourth.wait();
        // The last dvz to exit closes the window, as the user would, also when its
        // console window is closed.
        unsafe { on_console_end(windows_sys::Win32::System::Console::CTRL_CLOSE_EVENT) };
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while chrome_running(&profile) && std::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
        let closed = !chrome_running(&profile);
        let _ = std::process::Command::new("powershell").args(["-NoProfile", "-Command", &format!(
            "Get-CimInstance Win32_Process -Filter \"Name='chrome.exe'\" | Where-Object {{ $_.CommandLine -like '*{}*' }} | ForEach-Object {{ Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }}",
            profile.display())]).status();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = std::fs::remove_dir_all(&root);
        assert!(kept, "recent activity closed Chrome");
        assert!(idle_closed, "half an hour without a tool call left Chrome running");
        assert!(window_closed, "closing the last work tab left Chrome running");
        assert!(closed, "close_when_last left Chrome running");
    }
}
