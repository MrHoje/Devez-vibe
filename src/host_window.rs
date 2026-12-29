//! Whether anybody can see this terminal, so streamed text is painted in batches
//! while its window is minimized or DevezCode is showing another room.

#[cfg(windows)]
pub use windows::visibility;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Visibility {
    #[default]
    Shown,
    /// The window is minimized or hidden. A phone may still mirror the screen.
    WindowHidden,
    /// DevezCode reports that neither the PC nor a phone is on this room.
    RoomHidden,
}

#[cfg(not(windows))]
pub fn visibility() -> Visibility {
    Visibility::Shown
}

#[cfg(windows)]
mod windows {
    use std::{collections::HashMap, sync::OnceLock};

    use super::Visibility;
    use crate::devezcode;
    use windows_sys::{
        Win32::{
            Foundation::{CloseHandle, HWND, INVALID_HANDLE_VALUE, LPARAM},
            System::{
                Console::GetConsoleWindow,
                Diagnostics::ToolHelp::{
                    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
                    TH32CS_SNAPPROCESS,
                },
            },
            UI::WindowsAndMessaging::{
                EnumWindows, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetShellWindow,
                GetWindow, GetWindowLongW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
                WS_EX_TOOLWINDOW,
            },
        },
        core::BOOL,
    };

    /// Unknown hosts (SSH, a daemon without a window) count as shown: text arriving
    /// in jumps on a visible screen is worse than a few wasted frames.
    pub fn visibility() -> Visibility {
        unsafe {
            // Windows Terminal owns the pseudo console's window, and a classic
            // console is its own window. Asked every time because a tab can be
            // dragged into another window.
            let console = GetConsoleWindow();
            if !console.is_null() {
                let window = GetAncestor(console, GA_ROOTOWNER);
                if !window.is_null() && (window != console || IsWindowVisible(console) != 0) {
                    // A DevezCode session opened in an outside terminal is also
                    // previewed in its room, so both have to be out of sight.
                    let hidden = (IsIconic(window) != 0 || IsWindowVisible(window) == 0)
                        && devezcode::room_shown(None) != Some(true);
                    return if hidden { Visibility::WindowHidden } else { Visibility::Shown };
                }
            }
        }
        // Other hosts, DevezCode included, leave that window unowned, so the
        // nearest ancestor process with a window is the one drawing the terminal.
        // shortcut: 부모 PID 재사용은 거르지 않는다, 시작 직후 한 번만 찾는 방식을 바꾸면 생성 시각을 비교한다
        static HOST: OnceLock<Option<u32>> = OnceLock::new();
        let Some(host) = *HOST.get_or_init(host_process) else {
            return Visibility::Shown;
        };
        match devezcode::room_shown(Some(host)) {
            Some(true) => Visibility::Shown,
            Some(false) => Visibility::RoomHidden,
            None if process_windows(host).shown => Visibility::Shown,
            None => Visibility::WindowHidden,
        }
    }

    fn host_process() -> Option<u32> {
        let parents = parent_processes();
        let mut shell = 0;
        unsafe { GetWindowThreadProcessId(GetShellWindow(), &mut shell) };
        let mut pid = std::process::id();
        // A reused PID can close the chain into a loop.
        for _ in 0..16 {
            pid = *parents.get(&pid)?;
            if pid == 0 || pid == shell {
                return None;
            }
            if process_windows(pid).any {
                return Some(pid);
            }
        }
        None
    }

    fn parent_processes() -> HashMap<u32, u32> {
        let mut parents = HashMap::new();
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return parents;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 {
                parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        parents
    }

    struct ProcessWindows {
        pid: u32,
        /// It has an application window, minimized or not.
        any: bool,
        /// At least one of them is on screen.
        shown: bool,
    }

    fn process_windows(pid: u32) -> ProcessWindows {
        let mut windows = ProcessWindows { pid, any: false, shown: false };
        unsafe { EnumWindows(Some(visit), &raw mut windows as LPARAM) };
        windows
    }

    unsafe extern "system" fn visit(window: HWND, windows: LPARAM) -> BOOL {
        let windows = unsafe { &mut *(windows as *mut ProcessWindows) };
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(window, &mut pid);
            if pid == windows.pid
                && IsWindowVisible(window) != 0
                && GetWindow(window, GW_OWNER).is_null()
                && GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW == 0
            {
                windows.any = true;
                windows.shown |= IsIconic(window) == 0;
            }
        }
        BOOL::from(!windows.shown)
    }
}
