use std::{
    env, fs,
    fs::File,
    io::{self, IsTerminal, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::language::tr;

/// npm package that publishes the `dvz` binary.
const PACKAGE: &str = "devez-vibe";
/// Registry lookups are cached so startup stays offline-friendly.
pub const CHECK_INTERVAL_SECS: u64 = 60 * 30;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(4);

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Korean release notes shown on the welcome screen.
pub const RELEASE_NOTES: &[&str] = &[
    "백그라운드 작업이 남은 채 Claude Code가 멈추거나 비정상 종료되면 약 100초 안에 감지해 작업을 자동으로 이어가고, 재개 뒤 Updated Plan의 진행 단계도 계속 갱신합니다.",
    "답변의 하위 목록, 표, 인용문, 굵은 글씨가 깨지거나 기호 그대로 보이던 문제를 고치고, 표 안의 링크도 눌러 열 수 있게 했습니다.",
    "접힌 줄을 복사하면 띄어쓰기가 빠지고, 입력창의 긴 글을 복사하면 줄바꿈이 끼어들던 문제를 고쳤습니다.",
    "Builder가 결과부터 더 짧게 답하도록 다듬고, 긴 답변 끝의 결론 막대를 `Point` 제목과 Builder 색으로 바꿨습니다.",
    "Claude가 예, 아니오 승인은 본문으로 묻고 선택지가 여럿일 때만 질문 창을 띄우며, 한국어 요청에서는 긴 영어 진행 설명을 숨깁니다.",
];

/// The same notes, line for line, for `/language english`.
pub const RELEASE_NOTES_EN: &[&str] = &[
    "If Claude Code hangs or crashes with background work still running, it is detected within about 100 seconds and the work continues on its own, and Updated Plan keeps advancing after the restart.",
    "Nested lists, tables, quotes, and bold text in answers no longer break or show raw symbols, and links inside tables can be clicked.",
    "Copying wrapped lines keeps their spaces, and copying long composer text no longer adds line breaks.",
    "Builder leads with the result in shorter answers, and the bar that ends its long answers now has the title `Point` and the Builder color.",
    "Claude asks for yes-or-no approval in its answer and opens the question window only to choose between options, and hides long English progress notes when you write in Korean.",
];

const _: () = assert!(RELEASE_NOTES.len() == RELEASE_NOTES_EN.len(), "every release note needs an English line");

pub fn release_notes() -> &'static [&'static str] {
    tr(RELEASE_NOTES, RELEASE_NOTES_EN)
}

/// Latest published version, only when it is newer than the running build.
pub async fn check_for_update() -> Option<String> {
    if env::var_os("DEVEZ_VIBE_NO_UPDATE_CHECK").is_some() {
        return None;
    }

    let cache = cache_path();
    let latest = match cache.as_ref().and_then(read_cache) {
        Some(latest) => latest,
        None => {
            let latest = fetch_latest().await?;
            if let Some(path) = cache.as_ref() {
                write_cache(path, &latest);
            }
            latest
        }
    };

    is_newer(&latest, CURRENT_VERSION).then_some(latest)
}

/// Downloads and validates the release before asking npm to replace the global
/// package. npm stages package changes itself, so the active console can stay open.
pub fn run_self_update() -> Result<()> {
    let stage_path = env::temp_dir().join(format!(
        "devez-vibe-update-stage-{}-{}",
        std::process::id(),
        now_secs()
    ));
    fs::create_dir_all(&stage_path)
        .context(tr("업데이트 임시 폴더를 만들지 못했습니다.", "Couldn't create the update staging folder."))?;

    let result = install_update(&stage_path);
    let _ = fs::remove_dir_all(&stage_path);
    result
}

fn install_update(stage_path: &PathBuf) -> Result<()> {
    let stage = stage_path.to_string_lossy();
    let latest_package = format!("{PACKAGE}@latest");
    let staged = run_npm_with_progress(
        stage_path,
        "download",
        tr("새 버전 다운로드와 무결성 검사", "Downloading and verifying the new version"),
        &[
            "install",
            "--prefix",
            &stage,
            "--ignore-scripts",
            "--no-audit",
            "--no-fund",
            "--prefer-online",
            &latest_package,
        ],
    )?;
    if !staged {
        anyhow::bail!(tr(
            "새 버전을 내려받지 못해 기존 설치를 유지합니다.",
            "Couldn't download the new version, so the current install stays.",
        ));
    }

    let staged_exe = stage_path
        .join("node_modules")
        .join(PACKAGE)
        .join("bin")
        .join("dvz.exe");
    let version = Command::new(&staged_exe)
        .arg("--version")
        .output()
        .context(tr(
            "내려받은 실행 파일을 실행하지 못해 기존 설치를 유지합니다.",
            "Couldn't run the downloaded executable, so the current install stays.",
        ))?;
    if !version.status.success() {
        anyhow::bail!(tr(
            "내려받은 실행 파일을 검증하지 못해 기존 설치를 유지합니다.",
            "Couldn't verify the downloaded executable, so the current install stays.",
        ));
    }
    let latest = executable_version(&version.stdout)
        .filter(|candidate| parse_version(candidate).is_some())
        .context(tr(
            "내려받은 실행 파일의 버전을 확인하지 못해 기존 설치를 유지합니다.",
            "Couldn't read the downloaded executable's version, so the current install stays.",
        ))?;
    if latest != CURRENT_VERSION && !is_newer(latest, CURRENT_VERSION) {
        println!(
            "{}",
            tr(
                format!("현재 v{CURRENT_VERSION}이 게시된 v{latest}보다 최신이므로 변경하지 않습니다."),
                format!("The running v{CURRENT_VERSION} is newer than the published v{latest}, so nothing changes."),
            )
        );
        return Ok(());
    }
    println!("Devez Vibe v{CURRENT_VERSION} → v{latest}");

    println!("{}", tr("완료: 실행 파일 검증", "Done: executable verified"));
    let configured = run_npm_with_progress(
        stage_path,
        "configure",
        tr("구성 요소 설치", "Installing components"),
        &[
            "rebuild",
            "--prefix",
            &stage,
            PACKAGE,
            "--no-audit",
            "--no-fund",
        ],
    )?;
    if !configured {
        anyhow::bail!(tr(
            "구성 요소를 설치하지 못해 기존 버전을 유지합니다.",
            "Couldn't install the components, so the current version stays.",
        ));
    }

    let version_root = managed_version_root(latest)?;
    let managed_exe = version_root
        .join("node_modules")
        .join(PACKAGE)
        .join("bin")
        .join("dvz.exe");
    if version_root.exists() {
        let existing = Command::new(&managed_exe).arg("--version").output();
        if !existing.is_ok_and(|output| {
            output.status.success() && executable_version(&output.stdout) == Some(latest)
        }) {
            let root = version_root.display();
            anyhow::bail!(tr(
                format!("기존 업데이트 파일이 손상되어 현재 버전을 유지합니다: {root}"),
                format!("The existing update files are damaged, so the current version stays: {root}"),
            ));
        }
    } else {
        fs::create_dir_all(
            version_root
                .parent()
                .context(tr("버전 저장 경로가 올바르지 않습니다.", "The version storage path is invalid."))?,
        )
        .context(tr("버전 저장 폴더를 만들지 못했습니다.", "Couldn't create the version storage folder."))?;
        fs::rename(stage_path, &version_root)
            .context(tr("검증된 버전을 저장하지 못했습니다.", "Couldn't store the verified version."))?;
    }

    activate_version(&managed_exe)?;
    if let Some(versions) = version_root.parent() {
        prune_versions(versions, &[latest, CURRENT_VERSION]);
    }
    println!("{}", tr("완료: 다음 실행 버전 전환", "Done: switched the version for the next launch"));
    println!(
        "{}",
        tr(
            format!("Devez Vibe v{latest} 설치를 마쳤습니다. 새로 실행하는 세션부터 적용됩니다."),
            format!("Installed Devez Vibe v{latest}. It applies to sessions started from now on."),
        )
    );
    Ok(())
}

fn executable_version(output: &[u8]) -> Option<&str> {
    std::str::from_utf8(output).ok()?.split_whitespace().last()
}

fn npm_command() -> Command {
    let mut command = Command::new("npm.cmd");
    if env::var_os("FORCE_COLOR").is_some() {
        command.env_remove("NO_COLOR");
    }
    command
}

fn managed_version_root(version: &str) -> Result<PathBuf> {
    let local_app_data = env::var_os("LOCALAPPDATA")
        .context(tr(
            "LOCALAPPDATA 환경변수를 찾지 못해 업데이트를 저장할 수 없습니다.",
            "Can't store the update because the LOCALAPPDATA variable is missing.",
        ))?;
    Ok(PathBuf::from(local_app_data)
        .join("DevezVibe")
        .join("versions")
        .join(version))
}

/// 더 쓰지 않는 버전 폴더를 지운다. 다른 세션이 실행 중인 버전은 파일이 잠겨
/// 삭제에 실패하므로 그대로 두고 다음 업데이트에서 다시 시도한다.
fn prune_versions(root: &Path, keep: &[&str]) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if keep.contains(&name.to_string_lossy().as_ref()) {
            continue;
        }
        let _ = fs::remove_dir_all(entry.path());
    }
}

fn activate_version(executable: &PathBuf) -> Result<()> {
    let pointer = executable
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "DevezVibe"))
        .context(tr(
            "업데이트 실행 파일의 저장 경로가 올바르지 않습니다.",
            "The update executable's storage path is invalid.",
        ))?
        .join("current-executable.txt");
    let temporary = pointer.with_extension(format!("{}.tmp", std::process::id()));
    let backup = pointer.with_extension("bak");

    let mut file = File::create(&temporary)
        .context(tr("버전 전환 파일을 만들지 못했습니다.", "Couldn't create the version switch file."))?;
    writeln!(file, "{}", executable.display())
        .context(tr("버전 전환 파일을 쓰지 못했습니다.", "Couldn't write the version switch file."))?;
    file.sync_all()
        .context(tr("버전 전환 파일을 저장하지 못했습니다.", "Couldn't save the version switch file."))?;

    if pointer.exists() {
        let _ = fs::remove_file(&backup);
        fs::rename(&pointer, &backup)
            .context(tr("현재 버전 정보를 백업하지 못했습니다.", "Couldn't back up the current version record."))?;
    }
    if let Err(error) = fs::rename(&temporary, &pointer) {
        if backup.exists() {
            let _ = fs::rename(&backup, &pointer);
        }
        return Err(error).context(tr("새 버전을 활성화하지 못했습니다.", "Couldn't activate the new version."));
    }
    let _ = fs::remove_file(backup);
    Ok(())
}

fn run_npm_with_progress(
    stage_path: &PathBuf,
    log_name: &str,
    label: &str,
    args: &[&str],
) -> Result<bool> {
    let log_path = stage_path.join(format!("npm-{log_name}.log"));
    let log = File::create(&log_path).context(tr("업데이트 로그를 만들지 못했습니다.", "Couldn't create the update log."))?;
    let mut command = npm_command();
    command
        .args(args)
        .stdout(Stdio::from(
            log.try_clone().context(tr("업데이트 로그를 열지 못했습니다.", "Couldn't open the update log."))?,
        ))
        .stderr(Stdio::from(log));
    let mut child = command
        .spawn()
        .context(tr(
            "npm을 실행하지 못했습니다. Node.js와 npm 설치를 확인하세요.",
            "Couldn't run npm. Check that Node.js and npm are installed.",
        ))?;

    let interactive = io::stdout().is_terminal();
    let frames = ['|', '/', '-', '\\'];
    let mut frame = 0;
    loop {
        if let Some(status) =
            child.try_wait().context(tr("npm 실행 상태를 확인하지 못했습니다.", "Couldn't check the npm run status."))?
        {
            if interactive {
                print!("\r");
            }
            if status.success() {
                println!("{}", tr(format!("완료: {label}"), format!("Done: {label}")));
                let _ = fs::remove_file(&log_path);
                return Ok(true);
            }
            println!("{}", tr(format!("실패: {label}"), format!("Failed: {label}")));
            if let Ok(details) = fs::read_to_string(&log_path)
                && !details.trim().is_empty()
            {
                eprintln!("{}\n{}", tr("오류 상세:", "Error details:"), details.trim());
            }
            return Ok(false);
        }

        if interactive {
            print!("\r{}: {label} {}", tr("진행 중", "In progress"), frames[frame % frames.len()]);
            io::stdout()
                .flush()
                .context(tr("진행 상태를 표시하지 못했습니다.", "Couldn't show the progress."))?;
            frame += 1;
        } else if frame == 0 {
            println!("{}: {label}", tr("진행 중", "In progress"));
            frame = 1;
        }
        thread::sleep(Duration::from_millis(100));
    }
}

async fn fetch_latest() -> Option<String> {
    let client = reqwest::Client::builder()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(format!("devez-vibe/{CURRENT_VERSION}"))
        .build()
        .ok()?;
    let body = client
        .get(format!("https://registry.npmjs.org/{PACKAGE}/latest"))
        .header("accept", "application/vnd.npm.install-v1+json")
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .text()
        .await
        .ok()?;
    serde_json::from_str::<Value>(&body)
        .ok()?
        .get("version")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn cache_path() -> Option<PathBuf> {
    env::var_os("APPDATA").map(|app_data| {
        PathBuf::from(app_data)
            .join("DevezCode")
            .join("update-check.json")
    })
}

/// Cached version, or `None` when the entry is missing or stale.
fn read_cache(path: &PathBuf) -> Option<String> {
    let root = fs::read_to_string(path)
        .ok()
        .and_then(|json| serde_json::from_str::<Value>(&json).ok())?;
    let checked_at = root.get("checkedAt").and_then(Value::as_u64)?;
    let latest = root.get("latest").and_then(Value::as_str)?;
    (now_secs().saturating_sub(checked_at) < CHECK_INTERVAL_SECS).then(|| latest.to_owned())
}

fn write_cache(path: &PathBuf, latest: &str) {
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let payload = json!({ "checkedAt": now_secs(), "latest": latest });
    let _ = fs::write(path, payload.to_string());
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn is_newer(latest: &str, current: &str) -> bool {
    match (parse_version(latest), parse_version(current)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    }
}

/// Numeric `major.minor.patch` core; pre-release and build metadata are ignored.
fn parse_version(version: &str) -> Option<(u64, u64, u64)> {
    let core = version
        .trim()
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().unwrap_or("0").parse().ok()?;
    let patch = parts.next().unwrap_or("0").parse().ok()?;
    Some((major, minor, patch))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_cache_expires_after_thirty_minutes() {
        let path = env::temp_dir().join(format!("dvz-update-cache-test-{}.json", std::process::id()));
        write_cache(&path, "1.8.3");
        assert_eq!(read_cache(&path).as_deref(), Some("1.8.3"));
        fs::write(&path, json!({
            "checkedAt": now_secs() - 30 * 60,
            "latest": "1.8.3"
        }).to_string()).unwrap();
        assert_eq!(read_cache(&path), None);
        fs::write(&path, "invalid json").unwrap();
        assert_eq!(read_cache(&path), None);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn detects_newer_versions() {
        assert!(is_newer("0.11.9", "0.4.9"));
        assert!(is_newer("1.0.0", "0.11.9"));
        assert!(is_newer("0.4.10", "0.4.9"));
    }

    #[test]
    fn ignores_same_or_older_versions() {
        assert!(!is_newer("0.4.9", "0.4.9"));
        assert!(!is_newer("0.4.8", "0.4.9"));
        assert!(!is_newer("not-a-version", "0.4.9"));
    }

    #[test]
    fn parses_prerelease_core() {
        assert_eq!(parse_version("v1.2.3-beta.1"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.2"), Some((1, 2, 0)));
    }

    #[test]
    fn extracts_version_from_staged_executable() {
        assert_eq!(executable_version(b"dvz 1.7.73\r\n"), Some("1.7.73"));
        assert_eq!(executable_version(b""), None);
    }

    #[test]
    fn prune_keeps_only_requested_versions() {
        let root = env::temp_dir().join(format!("dvz-prune-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        for version in ["1.8.2", "1.8.25", "1.8.26"] {
            fs::create_dir_all(root.join(version).join("node_modules")).unwrap();
        }
        prune_versions(&root, &["1.8.26", "1.8.25"]);
        let mut left: Vec<String> = fs::read_dir(&root)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        left.sort();
        assert_eq!(left, ["1.8.25", "1.8.26"]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn npm_launcher_uses_managed_version_with_packaged_fallback() {
        let launcher = include_str!("../npm/bin/dvz.js");
        assert!(launcher.contains("current-executable.txt"));
        assert!(launcher.contains("packageExecutable"));
        assert!(launcher.contains("existsSync(candidate)"));
    }
}
