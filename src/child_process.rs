use tokio::process::Command;

#[cfg(windows)]
use std::os::windows::process::CommandExt;
#[cfg(windows)]
use windows_sys::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

#[cfg(windows)]
const BACKEND_CREATION_FLAGS: u32 = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW;

/// 백엔드가 다시 띄우는 MCP 서버 같은 손자 프로세스는 백엔드만 종료해서는 정리되지
/// 않는다. 백엔드마다 작업 개체를 하나 두고 이 값을 백엔드와 함께 버리면, 세션이나
/// 제공자만 바꿔 닫을 때도 커널이 트리째 종료한다. dvz가 어떤 경로로 끝나든 핸들이
/// 닫히므로 같은 정리가 일어난다.
#[cfg(windows)]
pub struct BackendJob {
    handle: usize,
    chrome_temp: Option<std::path::PathBuf>,
}

#[cfg(not(windows))]
pub struct BackendJob;

#[cfg(windows)]
impl Drop for BackendJob {
    fn drop(&mut self) {
        let mut sessions = self
            .chrome_temp
            .as_deref()
            .map(|temp| closing_chrome_sessions(temp, self.handle))
            .unwrap_or_default();
        unsafe { windows_sys::Win32::Foundation::CloseHandle(self.handle as _) };

        // Windows releases the launcher and Chrome's lock asynchronously. Only this job's
        // copies are waited for, together for at most 750 ms; an older orphan that is still
        // locked or will not delete is left to the launcher's own sweep.
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(750);
        while !sessions.is_empty() {
            sessions.retain(|(path, pid, in_job)| {
                if !owner_exited_or_in_job(*pid, None)
                    || !matches!(path.join("lockfile").try_exists(), Ok(false))
                {
                    return *in_job;
                }
                if chrome_session_owner(path) != Some(*pid) {
                    return false;
                }
                match remove_chrome_session(path) {
                    Ok(()) => false,
                    Err(error) => *in_job && error.kind() != std::io::ErrorKind::NotFound,
                }
            });
            if sessions.is_empty() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
}

#[cfg(windows)]
pub fn adopt_backend(child: &tokio::process::Child) -> Option<BackendJob> {
    use windows_sys::Win32::Foundation::CloseHandle;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };

    sweep_browser_profiles_once();
    let process = child.raw_handle()?;
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let configured = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            std::ptr::from_ref(&limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if configured == 0 || AssignProcessToJobObject(job, process) == 0 {
            CloseHandle(job);
            return None;
        }
        Some(BackendJob {
            handle: job as usize,
            chrome_temp: None,
        })
    }
}

#[cfg(not(windows))]
pub fn adopt_backend(_: &tokio::process::Child) -> Option<BackendJob> {
    None
}

#[cfg(not(windows))]
pub use self::adopt_backend as adopt_browser_backend;

#[cfg(windows)]
pub fn adopt_browser_backend(child: &tokio::process::Child) -> Option<BackendJob> {
    let mut job = adopt_backend(child)?;
    job.chrome_temp = if cfg!(test) { None } else { chrome_session_temp() };
    Some(job)
}

// The copies come from a launcher kept outside this repository, at
// %LOCALAPPDATA%\devez-chrome\launch.mjs (.knowledge/Claude-Codex-크롬-로그인과-프로필.md).
// Without it there is nothing to clean, so other machines skip the TEMP scan. It writes
// to Node's os.tmpdir(), which reads TEMP before TMP, unlike std::env::temp_dir().
#[cfg(windows)]
fn chrome_session_temp() -> Option<std::path::PathBuf> {
    let local = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.join("devez-chrome").join("launch.mjs").is_file().then(|| {
        std::env::var_os("TEMP").map_or_else(std::env::temp_dir, std::path::PathBuf::from)
    })
}

// Deletes devez-owner last, so a copy that a failed delete leaves behind still names its
// owner for the next attempt and for the launcher's sweep.
#[cfg(windows)]
fn remove_chrome_session(path: &std::path::Path) -> std::io::Result<()> {
    for entry in std::fs::read_dir(path)? {
        let entry = entry?;
        if entry.file_name() == "devez-owner" {
            continue;
        }
        let child = entry.path();
        if entry.file_type()?.is_dir() {
            std::fs::remove_dir_all(&child)?;
        } else {
            // A link is removed, never followed; a directory link needs remove_dir.
            std::fs::remove_file(&child).or_else(|_| std::fs::remove_dir(&child))?;
        }
    }
    std::fs::remove_file(path.join("devez-owner"))?;
    std::fs::remove_dir(path)
}

// Codex can terminate the MCP launcher before its exit handler runs. A live
// launcher owns its copy even before Chrome opens and creates a lockfile. The flag
// marks copies owned inside this job, as opposed to orphans whose owner already exited.
#[cfg(windows)]
fn closing_chrome_sessions(temp: &std::path::Path, job: usize) -> Vec<(std::path::PathBuf, u32, bool)> {
    let mut sessions = Vec::new();
    let Ok(entries) = std::fs::read_dir(temp) else {
        return sessions;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.strip_prefix("devez_chrome_session-")) else {
            continue;
        };
        if id.len() != 6 || !id.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let path = entry.path();
        if let Some(pid) = chrome_session_owner(&path) {
            let exited = owner_exited_or_in_job(pid, None);
            if exited || owner_exited_or_in_job(pid, Some(job)) {
                sessions.push((path, pid, !exited));
            }
        }
    }
    sessions
}

#[cfg(windows)]
fn chrome_session_owner(path: &std::path::Path) -> Option<u32> {
    use std::os::windows::fs::MetadataExt;
    use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;

    let dir = path.symlink_metadata().ok()?;
    if !dir.is_dir() || dir.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let owner = path.join("devez-owner");
    let file = owner.symlink_metadata().ok()?;
    if !file.is_file() || file.len() > 10 || file.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return None;
    }
    let pid = std::fs::read_to_string(owner).ok()?.parse::<u32>().ok()?;
    (pid != 0).then_some(pid)
}

#[cfg(windows)]
fn owner_exited_or_in_job(pid: u32, job: Option<usize>) -> bool {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INVALID_PARAMETER, GetLastError, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::System::JobObjects::IsProcessInJob;
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };
    unsafe {
        let process = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return GetLastError() == ERROR_INVALID_PARAMETER;
        }
        let mut member = 0;
        let closing = WaitForSingleObject(process, 0) == WAIT_OBJECT_0
            || job.is_some_and(|handle| {
                IsProcessInJob(process, handle as _, &mut member) != 0 && member != 0
            });
        CloseHandle(process);
        closing
    }
}

/// Closing a backend job kills chrome-devtools-mcp before puppeteer deletes the
/// `--isolated` profile it made in TEMP, about 15 MB per session. Sweep them once
/// per run, off the UI thread, when the first backend starts.
#[cfg(windows)]
fn sweep_browser_profiles_once() {
    static SWEEP: std::sync::Once = std::sync::Once::new();
    // Unit tests start backends too and must not touch the developer's TEMP.
    if cfg!(test) {
        return;
    }
    SWEEP.call_once(|| {
        std::thread::spawn(|| {
            remove_orphaned_browser_profiles(&std::env::temp_dir(), std::time::Duration::from_secs(600));
        });
    });
}

/// A running Chrome, headless too, holds `lockfile` in its profile, and the file
/// goes with the process. `min_age` spares a folder puppeteer has just made
/// before Chrome takes that lock.
#[cfg(windows)]
fn remove_orphaned_browser_profiles(temp: &std::path::Path, min_age: std::time::Duration) {
    let Ok(entries) = std::fs::read_dir(temp) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let settled = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= min_age);
        if settled
            && entry.file_name().to_string_lossy().starts_with("puppeteer_dev_chrome_profile-")
            && !path.join("lockfile").exists()
        {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

pub fn isolate_backend(command: &mut Command) {
    #[cfg(windows)]
    command.creation_flags(BACKEND_CREATION_FLAGS);

    normalize_color_environment(
        command,
        std::env::var_os("FORCE_COLOR").is_some(),
        std::env::var_os("NO_COLOR").is_some(),
    );
}

/// `FORCE_COLOR` already wins over `NO_COLOR`; removing the ignored value
/// preserves that result and prevents Node from printing a warning about it.
fn normalize_color_environment(
    command: &mut Command,
    force_color_present: bool,
    no_color_present: bool,
) {
    if force_color_present && no_color_present {
        command.env_remove("NO_COLOR");
    }
}

/// Keep a fire-and-forget launcher from inheriting the active TUI console.
#[cfg(windows)]
pub fn isolate_launcher(command: &mut std::process::Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub fn isolate_launcher(_: &mut std::process::Command) {}

#[cfg(test)]
mod tests {
    use super::normalize_color_environment;

    #[test]
    fn force_color_removes_only_the_conflicting_no_color_value() {
        let mut conflicting = tokio::process::Command::new("backend");
        normalize_color_environment(&mut conflicting, true, true);
        assert!(
            conflicting
                .as_std()
                .get_envs()
                .any(|(key, value)| { key == std::ffi::OsStr::new("NO_COLOR") && value.is_none() })
        );

        let mut no_force_color = tokio::process::Command::new("backend");
        normalize_color_environment(&mut no_force_color, false, true);
        assert!(no_force_color.as_std().get_envs().next().is_none());
    }

    /// 백엔드가 다시 띄운 프로세스도 같은 작업 개체에 상속되는지 확인한다.
    #[cfg(windows)]
    #[tokio::test]
    async fn the_backend_and_what_it_spawns_share_one_job() {
        use windows_sys::Win32::System::JobObjects::{
            JOBOBJECT_BASIC_PROCESS_ID_LIST, JobObjectBasicProcessIdList,
            QueryInformationJobObject,
        };

        let mut child = spawn_backend_with_a_child();
        let job = super::adopt_backend(&child).expect("작업 개체 생성 실패");

        let mut assigned = 0;
        for _ in 0..40 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            // 버퍼가 한 항목뿐이라 목록은 넘치지만 편입된 개수는 그대로 채워진다.
            let mut list: JOBOBJECT_BASIC_PROCESS_ID_LIST = unsafe { std::mem::zeroed() };
            unsafe {
                QueryInformationJobObject(
                    job.handle as _,
                    JobObjectBasicProcessIdList,
                    std::ptr::from_mut(&mut list).cast(),
                    size_of::<JOBOBJECT_BASIC_PROCESS_ID_LIST>() as u32,
                    std::ptr::null_mut(),
                )
            };
            assigned = list.NumberOfAssignedProcesses;
            if assigned >= 2 {
                break;
            }
        }
        let _ = child.kill().await;

        assert!(assigned >= 2, "손자 프로세스가 작업 개체에 없습니다: {assigned}");
    }

    /// 작업 개체를 버리면 세션만 닫아도 백엔드 트리가 끝난다.
    #[cfg(windows)]
    #[tokio::test]
    async fn dropping_the_job_ends_the_backend() {
        let mut child = spawn_backend_with_a_child();
        let job = super::adopt_backend(&child).expect("작업 개체 생성 실패");

        drop(job);

        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await;
        assert!(ended.is_ok(), "작업 개체를 닫았는데도 백엔드가 살아 있습니다.");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn chrome_session_cleanup_protects_idle_and_locked_profiles() {
        use std::fs;
        use std::os::windows::fs::OpenOptionsExt;

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root = std::env::temp_dir().join(format!("dvz-chrome-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir(&root).unwrap();
        let _cleanup = Cleanup(root.clone());

        let mut child = spawn_backend_with_a_child();
        let mut job = super::adopt_browser_backend(&child).unwrap();
        job.chrome_temp = Some(root.clone());
        let owner = child.id().unwrap().to_string();
        // A launcher Codex killed earlier: its process is gone, not merely signalled.
        let exited = {
            let mut gone = std::process::Command::new("cmd").args(["/d", "/c", "exit"]).spawn().unwrap();
            gone.wait().unwrap();
            gone.id().to_string()
        };
        let create = |name: &str, pid: &str| {
            let path = root.join(format!("devez_chrome_session-{name}"));
            fs::create_dir_all(path.join("Default")).unwrap();
            fs::write(path.join("Default").join("Cookies"), "signed in").unwrap();
            fs::write(path.join("devez-owner"), pid).unwrap();
            path
        };
        let session = create("ABC123", &owner);
        let locked = create("Locked", &owner);
        fs::write(locked.join("lockfile"), "").unwrap();
        let held = create("HeldOp", &owner);
        let orphan = create("Exited", &exited);
        let orphan_locked = create("ExLock", &exited);
        fs::write(orphan_locked.join("lockfile"), "").unwrap();
        let live = create("Active", &std::process::id().to_string());
        let invalid = create("BadPid", "invalid");
        let unrelated = create("unrelated", &owner);
        let target = root.join("junction-target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("devez-owner"), &exited).unwrap();
        let junction = root.join("devez_chrome_session-Juncti");
        let linked = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(&junction)
            .arg(&target)
            .output()
            .unwrap();
        assert!(linked.status.success(), "정션을 만들지 못했습니다.");

        let mut found: Vec<_> = super::closing_chrome_sessions(&root, job.handle)
            .into_iter()
            .map(|(path, _, in_job)| (path.file_name().unwrap().to_string_lossy().into_owned(), in_job))
            .collect();
        found.sort();
        let expected = [("ABC123", true), ("Exited", false), ("ExLock", false), ("HeldOp", true), ("Locked", true)];
        let mut expected: Vec<_> = expected.iter().map(|(id, in_job)| (format!("devez_chrome_session-{id}"), *in_job)).collect();
        expected.sort();
        assert_eq!(found, expected);

        // An open file that blocks the delete must not take the owner record with it.
        let busy = fs::OpenOptions::new().read(true).share_mode(0).open(held.join("Default").join("Cookies")).unwrap();
        drop(job);
        child.wait().await.unwrap();
        assert!(!session.exists());
        assert!(!orphan.exists());
        assert!(held.join("devez-owner").exists(), "삭제가 막힌 복사본의 소유 기록이 사라졌습니다.");
        for path in [&locked, &orphan_locked, &live, &invalid, &unrelated, &junction] {
            assert!(path.exists(), "{}", path.display());
        }
        assert!(target.join("devez-owner").exists(), "정션 너머의 폴더를 지웠습니다.");
        drop(busy);
    }

    /// 잠금 파일이 없고 만든 지 충분히 지난 puppeteer 크롬 임시 프로필만 지운다.
    #[cfg(windows)]
    #[test]
    fn only_orphaned_browser_profiles_are_removed() {
        let root = std::env::temp_dir().join(format!("dvz profile sweep {}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let orphan = root.join("puppeteer_dev_chrome_profile-orphan");
        let running = root.join("puppeteer_dev_chrome_profile-running");
        let other = root.join("chrome-profile");
        for dir in [&orphan, &running, &other] {
            std::fs::create_dir_all(dir.join("Default")).unwrap();
        }
        std::fs::write(running.join("lockfile"), "").unwrap();

        super::remove_orphaned_browser_profiles(&root, std::time::Duration::from_secs(3600));
        assert!(orphan.exists(), "방금 만든 폴더는 크롬이 잠그기 전일 수 있습니다.");

        std::thread::sleep(std::time::Duration::from_millis(50));
        super::remove_orphaned_browser_profiles(&root, std::time::Duration::ZERO);
        let left = (orphan.exists(), running.exists(), other.exists());
        std::fs::remove_dir_all(&root).unwrap();
        assert_eq!(left, (false, true, true));
    }

    /// 자식(`cmd.exe`)이 손자(`ping`)를 띄우고 그동안 살아 있는 백엔드를 흉내 낸다.
    #[cfg(windows)]
    fn spawn_backend_with_a_child() -> tokio::process::Child {
        let mut command = tokio::process::Command::new("cmd.exe");
        command
            .args(["/c", "ping -n 60 127.0.0.1 >nul"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped());
        super::isolate_backend(&mut command);
        command.spawn().expect("테스트용 백엔드 실행 실패")
    }

    #[cfg(windows)]
    #[test]
    fn backend_flags_isolate_console_and_ctrl_c() {
        use super::{BACKEND_CREATION_FLAGS, CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

        assert_ne!(BACKEND_CREATION_FLAGS & CREATE_NEW_PROCESS_GROUP, 0);
        assert_ne!(BACKEND_CREATION_FLAGS & CREATE_NO_WINDOW, 0);
    }
}
