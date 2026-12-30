#[cfg(any(windows, test))]
use std::time::Duration;
use std::{
    io,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

// AppServer declares this after its job handle, so recovery also runs after
// owned helpers are terminated during provider changes, shutdown, or unwinding.
pub struct RestoreOnDrop {
    enabled: Arc<AtomicBool>,
}

impl RestoreOnDrop {
    pub fn new(enabled: Arc<AtomicBool>) -> Self {
        Self { enabled }
    }
}

impl Drop for RestoreOnDrop {
    fn drop(&mut self) {
        // Configuration may acquire Computer Use after this guard is created.
        // Consult the live capability flag, not the initial config snapshot.
        if self.enabled.load(Ordering::Acquire) {
            // Closing a Windows job starts asynchronous process termination.
            // Give its overlay a short chance to disappear, even without a live
            // Tokio runtime. Do not leave a detached thread resetting cursors.
            #[cfg(all(windows, not(test)))]
            restore_on_drop_with(windows::restore_if_idle, std::thread::sleep);
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Observation {
    Idle,
    Deferred,
    Restored,
    Cancelled,
}

// Turn completion and native helper teardown are different events. In
// particular, an initially normal cursor is not proof that teardown is done.
#[cfg(any(windows, test))]
const TURN_PROBE_MILLIS: [u64; 8] = [0, 100, 250, 500, 1_000, 2_000, 3_000, 5_000];
#[cfg(any(windows, test))]
const MIN_SETTLE_MILLIS: u64 = 1_000;

pub async fn restore_after_turn() -> io::Result<()> {
    #[cfg(all(windows, not(test)))]
    return restore_after_turn_with(windows::restore_if_idle).await.map(|_| ());
    #[cfg(any(not(windows), test))]
    Ok(())
}

/// Serialize each complete native probe and cursor reload with the host's next
/// Computer Use start. Aborting an async task alone cannot stop a synchronous
/// probe already running between EnumWindows and SystemParametersInfoW.
pub async fn restore_after_turn_guarded(gate: Arc<Mutex<bool>>) -> io::Result<bool> {
    #[cfg(all(windows, not(test)))]
    return restore_after_turn_guarded_with(&gate, windows::restore_if_idle).await;
    #[cfg(any(not(windows), test))]
    {
        let _ = gate;
        Ok(false)
    }
}

#[cfg(any(windows, test))]
async fn restore_after_turn_guarded_with(
    gate: &Mutex<bool>,
    mut probe: impl FnMut() -> io::Result<Observation>,
) -> io::Result<bool> {
    restore_after_turn_with(|| {
        // A poisoned gate cannot prove the desktop is still ours to repair.
        let Ok(enabled) = gate.lock() else {
            return Ok(Observation::Cancelled);
        };
        if !*enabled {
            return Ok(Observation::Cancelled);
        }
        // Keep the lock through the entire probe, including the native reload.
        // The host must close this gate before starting a new CU operation.
        let result = probe();
        drop(enabled);
        result
    })
    .await
}

#[cfg(any(windows, test))]
async fn restore_after_turn_with(
    mut probe: impl FnMut() -> io::Result<Observation>,
) -> io::Result<bool> {
    let started = tokio::time::Instant::now();
    let mut last_error = None;
    let mut settle_after = None;
    let mut awaiting_settle = false;
    for millis in TURN_PROBE_MILLIS {
        tokio::time::sleep_until(started + Duration::from_millis(millis)).await;
        match probe() {
            Ok(Observation::Cancelled) => return Ok(false),
            Ok(Observation::Idle) => {
                let now = tokio::time::Instant::now();
                let deadline =
                    settle_after.get_or_insert(now + Duration::from_millis(MIN_SETTLE_MILLIS));
                if now >= *deadline {
                    return Ok(true);
                }
                last_error = None;
            }
            Ok(Observation::Restored) => {
                // A helper's cursor-manager child can restore a stale snapshot
                // after the first successful reload. Observe a quiet interval,
                // rather than equating the Win32 return value with completion.
                settle_after = Some(
                    tokio::time::Instant::now() + Duration::from_millis(MIN_SETTLE_MILLIS),
                );
                awaiting_settle = true;
                last_error = None;
            }
            Ok(Observation::Deferred) => {
                // Another active helper owns this desktop now. Do not mistake
                // intentional deferral for our unsuccessful restoration.
                settle_after = None;
                awaiting_settle = false;
                last_error = None;
            }
            // A transient desktop/enumeration failure must not discard the
            // remaining cleanup attempts. Only report a still-unresolved error.
            Err(error) => {
                settle_after = None;
                last_error = Some(error);
            }
        }
    }
    // An active helper may belong to the next turn or another client. Deferring
    // to it is intentional and is not a restoration failure or timeout.
    if let Some(error) = last_error {
        Err(error)
    } else if awaiting_settle {
        Err(io::Error::other(
            "Windows cursor reload could not be confirmed stable before the recovery deadline",
        ))
    } else {
        Ok(false)
    }
}

#[cfg(any(windows, test))]
fn reload_and_verify_with(
    reload: impl FnOnce() -> io::Result<()>,
    still_blank: impl FnOnce() -> io::Result<bool>,
) -> io::Result<Observation> {
    reload()?;
    // SPI_SETCURSORS can return success without replacing the blank resource.
    // Keep the bounded retry path alive and surface a persistent failure.
    if still_blank()? {
        Err(io::Error::other(
            "Windows accepted the cursor reload, but a system cursor is still transparent",
        ))
    } else {
        Ok(Observation::Restored)
    }
}

#[cfg(any(windows, test))]
fn restore_on_drop_with(
    mut probe: impl FnMut() -> io::Result<Observation>,
    mut sleep: impl FnMut(Duration),
) {
    let mut previous = 0;
    for millis in [0, 25, 75, 150, 250] {
        if millis != 0 {
            sleep(Duration::from_millis(millis - previous));
        }
        if matches!(probe(), Ok(Observation::Restored)) {
            break;
        }
        previous = millis;
    }
}

/// Returns true when a visible helper prevents restoring the system cursor.
pub fn restore_if_idle() -> io::Result<bool> {
    // Unit tests may inspect private, off-screen cursor bitmaps, but must never
    // reload the desktop cursor scheme as a side effect of app-server tests.
    #[cfg(all(windows, not(test)))]
    return windows::restore_if_idle().map(|state| state == Observation::Deferred);
    #[cfg(any(not(windows), test))]
    Ok(false)
}

pub fn helper_overlay_visible() -> bool {
    #[cfg(all(windows, not(test)))]
    return windows::helper_overlay_visible().unwrap_or(false);
    #[cfg(any(not(windows), test))]
    false
}

/// The program the computer helper starts as its guard (`cursor-guard`): this one, under
/// a name of its own, so that ending every dvz.exe at once does not end the guard too.
#[cfg(windows)]
pub fn guard_program() -> Option<std::path::PathBuf> {
    let exe = crate::plain_windows_path(std::env::current_exe().ok()?);
    let guard = exe.with_file_name("devez-cursor-guard.exe");
    let built = |path| std::fs::metadata(path).and_then(|file| Ok((file.len(), file.modified()?))).ok();
    if built(&guard) != built(&exe) {
        let _ = std::fs::remove_file(&guard);
        if std::fs::hard_link(&exe, &guard).is_err() {
            return Some(exe);
        }
    }
    Some(guard)
}

#[cfg(windows)]
pub use windows::{guard, restore_abandoned};

#[cfg(windows)]
mod windows {
    use super::{Observation, reload_and_verify_with};
    use std::{fs, io, mem::size_of, path::PathBuf, ptr, thread::sleep, time::Duration};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT},
        Graphics::Gdi::{
            BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
            DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetObjectW, SelectObject,
        },
        System::{
            Console::FreeConsole,
            Threading::{
                CreateEventW, CreateMutexW, INFINITE, OpenMutexW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
                PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::{
            CURSORINFO, DI_NORMAL, DrawIconEx, EnumWindows, GetClassNameW, GetCursorInfo,
            GetIconInfo, GetWindowThreadProcessId, HCURSOR, ICONINFO, IDC_APPSTARTING, IDC_ARROW,
            IDC_CROSS, IDC_HAND, IDC_HELP, IDC_IBEAM, IDC_NO, IDC_SIZEALL, IDC_SIZENESW,
            IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IDC_UPARROW, IDC_WAIT, IsWindowVisible,
            LoadCursorW, SPI_SETCURSORS, SystemParametersInfoW,
        },
    };

    pub(super) fn restore_if_idle() -> io::Result<Observation> {
        if helper_overlay_visible()? {
            return Ok(Observation::Deferred);
        }
        if !has_blank_system_cursor()? {
            return Ok(Observation::Idle);
        }
        // Reload the user's current scheme; do not replace it with a default
        // arrow or change ShowCursor's per-thread display counter.
        reload_and_verify_with(reload, has_blank_system_cursor)
    }

    fn reload() -> io::Result<()> {
        if unsafe { SystemParametersInfoW(SPI_SETCURSORS, 0, ptr::null_mut(), 0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    /// Reloads the user's cursors until they are seen to be back.
    fn restore_hidden() {
        let mut reloads = 0;
        loop {
            if reload().is_ok() {
                reloads += 1;
                // A scheme with a blank or missing cursor of its own never checks out.
                if matches!(has_blank_system_cursor(), Ok(false)) || reloads == 20 {
                    return;
                }
            }
            sleep(Duration::from_millis(250));
        }
    }

    const GUARD: &str = "cursor-guard-";

    fn guard_notes() -> Option<PathBuf> {
        Some(PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("DevezVibe"))
    }

    fn name(kind: &str, helper: u32) -> Vec<u16> {
        format!("Local\\{kind}-{helper}").encode_utf16().chain([0]).collect()
    }

    /// Hidden `cursor-guard <pid>`: brings the Windows pointer back when the computer
    /// helper that hides it ends, however it ends. The helper starts this through
    /// Explorer, outside the job that ends dvz and everything under it together, and
    /// hides nothing unless it finds the mutex held here.
    pub fn guard(helper: u32) {
        unsafe {
            FreeConsole();
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, helper);
            if process.is_null() || WaitForSingleObject(process, 0) != WAIT_TIMEOUT {
                return;
            }
            // Set by the helper for as long as the pointer is hidden.
            let hidden = CreateEventW(ptr::null(), 1, 0, name("DevezCursorHidden", helper).as_ptr());
            if hidden.is_null() {
                return;
            }
            let held = CreateMutexW(ptr::null(), 1, name("DevezCursorGuard", helper).as_ptr());
            if held.is_null() || GetLastError() == ERROR_ALREADY_EXISTS {
                return;
            }
            // Left behind only when this process is ended too; the next dvz then restores.
            let note = guard_notes().map(|notes| notes.join(format!("{GUARD}{helper}")));
            if let Some(note) = &note {
                let _ = fs::write(note, "");
            }
            WaitForSingleObject(process, INFINITE);
            // Not when the helper left it visible: a blank one is then another program's.
            if WaitForSingleObject(hidden, 0) == WAIT_OBJECT_0 {
                restore_hidden();
            }
            if let Some(note) = &note {
                let _ = fs::remove_file(note);
            }
        }
    }

    /// Brings the pointer back where a guard was ended before it could.
    pub fn restore_abandoned() {
        let Some(entries) = guard_notes().and_then(|notes| fs::read_dir(notes).ok()) else {
            return;
        };
        for entry in entries.flatten() {
            let file = entry.file_name();
            let Some(helper) = file.to_str().and_then(|file| file.strip_prefix(GUARD)?.parse().ok()) else {
                continue;
            };
            let held = unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, 0, name("DevezCursorGuard", helper).as_ptr()) };
            if !held.is_null() {
                unsafe { CloseHandle(held) };
                continue;
            }
            if !matches!(has_blank_system_cursor(), Ok(false)) {
                restore_hidden();
            }
            let _ = fs::remove_file(entry.path());
        }
    }

    pub(super) fn helper_overlay_visible() -> io::Result<bool> {
        let mut active = false;
        let enumerated = unsafe {
            EnumWindows(
                Some(find_helper_overlay),
                ptr::from_mut(&mut active) as LPARAM,
            )
        };
        if enumerated == 0 && !active {
            return Err(io::Error::last_os_error());
        }
        Ok(active)
    }

    fn has_blank_system_cursor() -> io::Result<bool> {
        unsafe {
            // Helpers can replace busy/resize cursors as well as the arrow.
            // LoadCursor retrieves the shared system resources. Inspect the
            // current one first, but never reset the global scheme solely
            // because an unrelated application selected a private blank cursor
            // or Windows suppressed it for touch/pen input.
            let cursors = [
                IDC_ARROW,
                IDC_IBEAM,
                IDC_HAND,
                IDC_WAIT,
                IDC_CROSS,
                IDC_UPARROW,
                IDC_SIZENWSE,
                IDC_SIZENESW,
                IDC_SIZEWE,
                IDC_SIZENS,
                IDC_SIZEALL,
                IDC_NO,
                IDC_APPSTARTING,
                IDC_HELP,
            ]
            .map(|id| LoadCursorW(ptr::null_mut(), id));
            let mut current = CURSORINFO {
                cbSize: size_of::<CURSORINFO>() as u32,
                ..Default::default()
            };
            if GetCursorInfo(&mut current) == 0 {
                return Err(io::Error::last_os_error());
            }
            let current = current.hCursor;
            if !current.is_null() && cursors.contains(&current) && is_blank(current)? {
                return Ok(true);
            }
            for cursor in cursors {
                if cursor.is_null() {
                    return Err(io::Error::other("Could not load a shared Windows cursor"));
                }
                if cursor != current && is_blank(cursor)? {
                    return Ok(true);
                }
            }
            Ok(false)
        }
    }

    unsafe extern "system" fn find_helper_overlay(window: HWND, state: LPARAM) -> i32 {
        unsafe {
            if IsWindowVisible(window) == 0 {
                return 1;
            }
            let mut class = [0; 256];
            let length = GetClassNameW(window, class.as_mut_ptr(), class.len() as i32);
            let mut helper = String::from_utf16_lossy(&class[..length.max(0) as usize])
                .starts_with("CodexComputerUse");
            if !helper {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
                if !process.is_null() {
                    let mut path = [0; 32768];
                    let mut length = path.len() as u32;
                    if QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut length) != 0 {
                        let path = String::from_utf16_lossy(&path[..length as usize]);
                        helper = matches!(
                            path.rsplit('\\')
                                .next()
                                .unwrap_or("")
                                .to_ascii_lowercase()
                                .as_str(),
                            "codex-computer-use.exe"
                                | "codex-computer-use-arm64.exe"
                                | "codex-computer-use-swift.exe"
                        );
                    }
                    CloseHandle(process);
                }
            }
            if helper {
                *(state as *mut bool) = true;
                return 0;
            }
            1
        }
    }

    /// Draw onto black and white off-screen surfaces. CURSOR_SHOWING and a
    /// non-null handle can both describe an entirely transparent cursor.
    fn is_blank(cursor: HCURSOR) -> io::Result<bool> {
        unsafe {
            let mut icon = ICONINFO::default();
            if GetIconInfo(cursor, &mut icon) == 0 {
                return Err(io::Error::last_os_error());
            }
            let mut bitmap = BITMAP::default();
            let monochrome = icon.hbmColor.is_null();
            let source = if monochrome {
                icon.hbmMask
            } else {
                icon.hbmColor
            };
            let read = GetObjectW(
                source,
                size_of::<BITMAP>() as i32,
                ptr::from_mut(&mut bitmap).cast(),
            );
            if !icon.hbmMask.is_null() {
                DeleteObject(icon.hbmMask);
            }
            if !icon.hbmColor.is_null() {
                DeleteObject(icon.hbmColor);
            }
            let width = bitmap.bmWidth;
            let height = if monochrome {
                bitmap.bmHeight / 2
            } else {
                bitmap.bmHeight
            };
            if read == 0 || width <= 0 || height <= 0 || width > 1024 || height > 1024 {
                return Err(io::Error::other("Could not read the Windows cursor bitmap"));
            }
            let dc = CreateCompatibleDC(ptr::null_mut());
            if dc.is_null() {
                return Err(io::Error::last_os_error());
            }
            let info = BITMAPINFO {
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
            let mut bits = ptr::null_mut();
            let surface =
                CreateDIBSection(dc, &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0);
            let blank = (|| {
                if surface.is_null() || bits.is_null() {
                    return Err(io::Error::last_os_error());
                }
                let previous = SelectObject(dc, surface);
                if previous.is_null() || previous as isize == -1 {
                    return Err(io::Error::last_os_error());
                }
                let count = (width * height) as usize;
                let result = [0, 0x00ff_ffff].into_iter().try_fold(true, |blank, background| {
                    if !blank {
                        return Ok(false);
                    }
                    std::slice::from_raw_parts_mut(bits.cast::<u32>(), count).fill(background);
                    if DrawIconEx(
                        dc,
                        0,
                        0,
                        cursor,
                        width,
                        height,
                        0,
                        ptr::null_mut(),
                        DI_NORMAL,
                    ) == 0 || GdiFlush() == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                    Ok(std::slice::from_raw_parts(bits.cast::<u32>(), count)
                        .iter()
                        .all(|pixel| pixel & 0x00ff_ffff == background))
                });
                SelectObject(dc, previous);
                result
            })();
            if !surface.is_null() {
                DeleteObject(surface);
            }
            DeleteDC(dc);
            blank
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use windows_sys::Win32::{
            Graphics::Gdi::CreateBitmap,
            UI::WindowsAndMessaging::{CreateCursor, CreateIconIndirect, DestroyCursor, SetSystemCursor},
        };

        /// Hides the real pointer for a moment, so it runs only when asked for.
        #[test]
        #[ignore]
        fn the_next_start_restores_what_an_ended_guard_left_hidden() {
            let note = guard_notes().unwrap().join(format!("{GUARD}{}", u32::MAX));
            for kind in [IDC_ARROW, IDC_IBEAM, IDC_HAND] {
                unsafe {
                    let blank = CreateCursor(ptr::null_mut(), 0, 0, 32, 32, [255u8; 128].as_ptr().cast(), [0u8; 128].as_ptr().cast());
                    SetSystemCursor(blank, kind as usize as u32);
                }
            }
            let hidden = has_blank_system_cursor();
            fs::write(&note, "").unwrap();
            restore_abandoned();
            let (left, noted) = (has_blank_system_cursor(), note.exists());
            restore_hidden();
            assert_eq!((hidden.unwrap(), left.unwrap(), noted), (true, false, false));
        }

        #[test]
        fn transparent_and_visible_monochrome_cursors_are_distinguished_off_screen() {
            for (and, xor, blank) in [(255u8, 0u8, true), (0, 0, false), (255, 255, false)] {
                let and = [and; 128];
                let xor = [xor; 128];
                unsafe {
                    let cursor = CreateCursor(
                        ptr::null_mut(),
                        0,
                        0,
                        32,
                        32,
                        and.as_ptr().cast(),
                        xor.as_ptr().cast(),
                    );
                    assert!(!cursor.is_null());
                    let actual = is_blank(cursor);
                    DestroyCursor(cursor);
                    assert_eq!(actual.unwrap(), blank);
                }
            }
        }

        #[test]
        fn transparent_color_and_opaque_black_cursors_are_distinguished_off_screen() {
            for (color, blank) in [(0u32, true), (0xff00_0000, false), (0xffff_ffff, false)] {
                unsafe {
                    let pixels = [color; 1024];
                    let mask = [255u8; 128];
                    let info = ICONINFO {
                        hbmColor: CreateBitmap(32, 32, 1, 32, pixels.as_ptr().cast()),
                        hbmMask: CreateBitmap(32, 32, 1, 1, mask.as_ptr().cast()),
                        ..Default::default()
                    };
                    let cursor = CreateIconIndirect(&info);
                    DeleteObject(info.hbmColor);
                    DeleteObject(info.hbmMask);
                    assert!(!cursor.is_null());
                    let actual = is_blank(cursor);
                    DestroyCursor(cursor);
                    assert_eq!(actual.unwrap(), blank, "color: {color:08x}");
                }
            }
        }

        #[test]
        fn invalid_cursor_cannot_confirm_release() {
            assert!(is_blank(ptr::null_mut()).is_err());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use tokio::time::Instant;

    #[tokio::test(start_paused = true)]
    async fn initially_normal_cursor_does_not_end_the_settle_window() {
        let started = Instant::now();
        let mut restored = false;
        restore_after_turn_with(|| {
            if !restored && started.elapsed() >= Duration::from_millis(750) {
                restored = true;
                Ok(Observation::Restored)
            } else {
                Ok(Observation::Idle)
            }
        })
        .await
        .unwrap();
        assert!(restored, "late helper teardown was not observed");
        assert_eq!(started.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn helper_that_releases_after_the_old_retry_window_is_recovered() {
        let started = Instant::now();
        let mut restored = false;
        restore_after_turn_with(|| {
            if restored {
                Ok(Observation::Idle)
            } else if started.elapsed() >= Duration::from_secs(2) {
                restored = true;
                Ok(Observation::Restored)
            } else {
                Ok(Observation::Deferred)
            }
        })
        .await
        .unwrap();
        assert!(restored);
        assert_eq!(started.elapsed(), Duration::from_secs(3));
    }

    #[tokio::test(start_paused = true)]
    async fn active_helper_is_deferred_without_a_false_timeout_warning() {
        let started = Instant::now();
        let mut probes = 0;
        let released = restore_after_turn_with(|| {
            probes += 1;
            Ok(Observation::Deferred)
        })
        .await
        .unwrap();
        assert!(!released);
        assert_eq!(probes, TURN_PROBE_MILLIS.len());
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn normal_desktop_finishes_after_the_minimum_settle_window() {
        let started = Instant::now();
        let mut probes = 0;
        let released = restore_after_turn_with(|| {
            probes += 1;
            Ok(Observation::Idle)
        })
        .await
        .unwrap();
        assert!(released);
        assert_eq!(probes, 5);
        assert_eq!(started.elapsed(), Duration::from_millis(MIN_SETTLE_MILLIS));
    }

    #[tokio::test(start_paused = true)]
    async fn release_requires_a_quiet_interval_after_the_last_active_probe() {
        for (clears_at, checked_at, expected) in [(1_000, 2_000, true), (5_000, 5_000, false)] {
            let started = Instant::now();
            let released = restore_after_turn_with(|| {
                Ok(if started.elapsed() < Duration::from_millis(clears_at) {
                    Observation::Deferred
                } else {
                    Observation::Idle
                })
            })
            .await
            .unwrap();
            assert_eq!(released, expected);
            assert_eq!(started.elapsed(), Duration::from_millis(checked_at));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn transient_native_errors_do_not_discard_later_recovery_attempts() {
        let mut probes = 0;
        restore_after_turn_with(|| {
            probes += 1;
            if probes < 4 {
                Err(io::Error::other("desktop is switching"))
            } else if probes == 4 {
                Ok(Observation::Restored)
            } else {
                Ok(Observation::Idle)
            }
        })
        .await
        .unwrap();
        assert_eq!(probes, 6);
    }

    #[tokio::test(start_paused = true)]
    async fn unresolved_native_error_is_reported_after_bounded_retries() {
        let started = Instant::now();
        let error = restore_after_turn_with(|| Err(io::Error::other("enumeration failed")))
            .await
            .unwrap_err();
        assert_eq!(error.to_string(), "enumeration failed");
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn restoration_finishes_without_repeated_global_resets() {
        let mut probes = 0;
        restore_after_turn_with(|| {
            probes += 1;
            Ok(if probes == 1 {
                Observation::Restored
            } else {
                Observation::Idle
            })
        })
        .await
        .unwrap();
        assert_eq!(probes, 5);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_cursor_manager_write_after_reload_is_observed_again() {
        let started = Instant::now();
        let mut reloads = Vec::new();
        restore_after_turn_with(|| {
            let elapsed = started.elapsed();
            if reloads.is_empty()
                || (reloads.len() == 1 && elapsed >= Duration::from_millis(500))
            {
                reloads.push(elapsed);
                Ok(Observation::Restored)
            } else {
                Ok(Observation::Idle)
            }
        })
        .await
        .unwrap();
        assert_eq!(reloads, [Duration::ZERO, Duration::from_millis(500)]);
        assert_eq!(started.elapsed(), Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn late_timer_wakeup_keeps_the_full_real_quiet_interval() {
        let restored_at = Arc::new(Mutex::new(None));
        let saved = restored_at.clone();
        let worker = tokio::spawn(async move {
            let mut probes = 0;
            restore_after_turn_with(|| {
                probes += 1;
                if probes == 2 {
                    *saved.lock().unwrap() = Some(Instant::now());
                    Ok(Observation::Restored)
                } else {
                    Ok(Observation::Idle)
                }
            })
            .await
            .unwrap();
        });
        tokio::task::yield_now().await;
        // Simulate a busy executor waking the 100ms probe much later.
        tokio::time::advance(Duration::from_millis(1_500)).await;
        worker.await.unwrap();
        let quiet = restored_at.lock().unwrap().unwrap().elapsed();
        assert!(
            quiet >= Duration::from_millis(MIN_SETTLE_MILLIS),
            "only {quiet:?} of actual quiet elapsed"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn successful_but_ineffective_reload_retries_then_reports_the_blank_cursor() {
        let started = Instant::now();
        let mut reloads = 0;
        let error = restore_after_turn_with(|| {
            reload_and_verify_with(
                || {
                    reloads += 1;
                    Ok(())
                },
                || Ok(true),
            )
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("still transparent"));
        assert_eq!(reloads, TURN_PROBE_MILLIS.len());
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn reload_at_the_deadline_does_not_claim_a_verified_quiet_interval() {
        let started = Instant::now();
        let error = restore_after_turn_with(|| {
            Ok(if started.elapsed() < Duration::from_secs(5) {
                Observation::Deferred
            } else {
                Observation::Restored
            })
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("confirmed stable"));
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn repeatedly_rehidden_cursors_do_not_extend_the_deadline_or_claim_success() {
        let started = Instant::now();
        let mut reloads = 0;
        let error = restore_after_turn_with(|| {
            reloads += 1;
            Ok(Observation::Restored)
        })
        .await
        .unwrap_err();
        assert!(error.to_string().contains("confirmed stable"));
        assert_eq!(reloads, TURN_PROBE_MILLIS.len());
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[test]
    fn successful_reload_must_verify_the_cursor_resource_is_no_longer_blank() {
        assert_eq!(
            reload_and_verify_with(|| Ok(()), || Ok(false)).unwrap(),
            Observation::Restored
        );
        assert!(reload_and_verify_with(|| Ok(()), || Ok(true)).is_err());
    }

    #[test]
    fn failed_reload_does_not_claim_success_from_a_later_probe() {
        let error = reload_and_verify_with(
            || Err(io::Error::other("reload failed")),
            || panic!("failed reload must not be treated as successful"),
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "reload failed");
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_recovery_cancels_all_future_probes() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };
        let probes = Arc::new(AtomicUsize::new(0));
        let worker_probes = probes.clone();
        let worker = tokio::spawn(restore_after_turn_with(move || {
            worker_probes.fetch_add(1, Ordering::Relaxed);
            Ok(Observation::Deferred)
        }));
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
        worker.abort();
        assert!(worker.await.unwrap_err().is_cancelled());
        let before = probes.load(Ordering::Relaxed);
        assert!(before > 0);
        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(probes.load(Ordering::Relaxed), before);
    }

    #[tokio::test(start_paused = true)]
    async fn closed_gate_skips_the_first_probe_and_stops_immediately() {
        let gate = Mutex::new(false);
        let started = Instant::now();
        let released = restore_after_turn_guarded_with(&gate, || panic!("closed gate must not probe"))
            .await
            .unwrap();
        assert!(!released);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn closing_gate_between_attempts_prevents_all_later_probes() {
        use std::sync::atomic::AtomicUsize;
        let gate = Arc::new(Mutex::new(true));
        let probes = Arc::new(AtomicUsize::new(0));
        let worker_gate = gate.clone();
        let worker_probes = probes.clone();
        let worker = tokio::spawn(async move {
            restore_after_turn_guarded_with(&worker_gate, || {
                worker_probes.fetch_add(1, Ordering::Relaxed);
                Ok(Observation::Deferred)
            })
            .await
        });
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(100)).await;
        tokio::task::yield_now().await;
        let before = probes.load(Ordering::Relaxed);
        assert!(before > 0);
        // This also verifies that recovery does not hold the gate while asleep.
        *gate.try_lock().expect("gate held across recovery sleep") = false;
        worker.await.unwrap().unwrap();
        assert_eq!(probes.load(Ordering::Relaxed), before);
    }

    #[tokio::test(start_paused = true)]
    async fn gate_is_held_through_the_entire_probe_and_released_afterward() {
        let gate = Mutex::new(true);
        restore_after_turn_guarded_with(&gate, || {
            assert!(matches!(
                gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            // Represents the mutation at the end of the native probe.
            assert!(matches!(
                gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            Ok(Observation::Idle)
        })
        .await
        .unwrap();
        assert!(gate.try_lock().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn native_probe_errors_do_not_leak_the_gate_lock() {
        let gate = Mutex::new(true);
        let mut probes = 0;
        restore_after_turn_guarded_with(&gate, || {
            probes += 1;
            assert!(matches!(
                gate.try_lock(),
                Err(std::sync::TryLockError::WouldBlock)
            ));
            if probes == 1 {
                Err(io::Error::other("transient native failure"))
            } else if probes == 2 {
                Ok(Observation::Restored)
            } else {
                Ok(Observation::Idle)
            }
        })
        .await
        .unwrap();
        assert_eq!(probes, 6, "retry must be able to reacquire the gate");
        assert!(gate.try_lock().is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn poisoned_gate_fails_closed_without_a_native_probe() {
        let gate = Mutex::new(true);
        let _ = std::panic::catch_unwind(|| {
            let _guard = gate.lock().unwrap();
            panic!("simulate owner panic");
        });
        assert!(gate.is_poisoned());
        restore_after_turn_guarded_with(&gate, || panic!("poisoned gate must not probe"))
            .await
            .unwrap();
    }

    #[test]
    fn drop_waits_for_delayed_cleanup_without_a_runtime() {
        let elapsed = Cell::new(Duration::ZERO);
        let mut restored = false;
        restore_on_drop_with(
            || {
                if elapsed.get() >= Duration::from_millis(75) {
                    restored = true;
                    Ok(Observation::Restored)
                } else {
                    Ok(Observation::Idle)
                }
            },
            |delay| elapsed.set(elapsed.get() + delay),
        );
        assert!(restored);
        assert_eq!(elapsed.get(), Duration::from_millis(75));
    }

    #[test]
    fn drop_never_waits_indefinitely_for_an_unrelated_helper() {
        let mut elapsed = Duration::ZERO;
        let mut probes = 0;
        restore_on_drop_with(
            || {
                probes += 1;
                Ok(Observation::Deferred)
            },
            |delay| elapsed += delay,
        );
        assert_eq!(probes, 5);
        assert_eq!(elapsed, Duration::from_millis(250));
    }
}
