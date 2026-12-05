use std::fmt::Write as _;
use std::io::{IsTerminal, Write, stdout};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{SystemTime, UNIX_EPOCH};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use ring::digest::{Context, SHA256};

use crate::language::tr;

const TITLE: &str = "⚡ Devez Vibe";
const RESUME_TOKEN_ENV: &str = "OSC7577_TOKEN";
static RESUME_TOKEN: OnceLock<String> = OnceLock::new();

pub(crate) fn take_resume_token() {
    if let Some(token) = std::env::var_os(RESUME_TOKEN_ENV) {
        // Called before Tokio starts, so the token never reaches backends or their tools.
        unsafe { std::env::remove_var(RESUME_TOKEN_ENV) };
        if let Ok(token) = token.into_string()
            && (22..=64).contains(&token.len())
            && token
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            let _ = RESUME_TOKEN.set(token);
        }
    }
}

pub(crate) fn is_rex_terminal() -> bool {
    std::env::var("TERM_PROGRAM").as_deref() == Ok("rex")
        && std::env::var_os("REX_BLOCK").is_some_and(|block| !block.is_empty())
        && stdout().is_terminal()
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Viewer {
    Unknown,
    Desktop,
    Ios,
}

pub(crate) fn terminal_viewer() -> Viewer {
    let Some(block) = std::env::var_os("REX_BLOCK") else {
        return Viewer::Unknown;
    };
    #[cfg(windows)]
    let mut command = {
        let Some(bin) = std::env::var_os("REX_BIN_DIR").map(std::path::PathBuf::from) else {
            return Viewer::Unknown;
        };
        if !bin.is_absolute() {
            return Viewer::Unknown;
        }
        Command::new(bin.join("rex.exe"))
    };
    #[cfg(not(windows))]
    let mut command = Command::new("rex");
    crate::child_process::isolate_launcher(&mut command);
    let Ok(output) = command
        .args(["--autostart=false", "--timeout=300ms", "do", "--json", "-s"])
        .arg(&block)
        .arg("-b")
        .arg(&block)
        .args(["-e", r#"
            local size = rex.block.call('com.superlogical.terminal', 'size', {})
            if not size then return false end
            local latest = size.desired and size.desired[1]
            local viewer = size.owner or (latest and latest.client_id)
            if not viewer then return false end
            local session = rex.session.list_clients({})
            for _, client in ipairs(session and session.clients or {}) do
                if client.client_id == viewer and client.connection_state ~= 'lost'
                    and client.info and client.info.kind == 'app' then
                    local platform = client.info.platform
                    if platform == 'ios' then return 'ios' end
                    if platform == 'macos' or platform == 'windows' or platform == 'linux'
                        or platform == 'freebsd' then return 'desktop' end
                end
            end
            return false
        "#])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
    else {
        return Viewer::Unknown;
    };
    match (output.status.success(), output.stdout.trim_ascii()) {
        (true, b"\"desktop\"") => Viewer::Desktop,
        (true, b"\"ios\"") => Viewer::Ios,
        _ => Viewer::Unknown,
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Activity {
    #[default]
    Idle,
    Working,
    Approval,
    Question,
    Authentication,
    Done,
    Error,
}

impl Activity {
    fn report(self) -> String {
        let (status, kind, message) = match self {
            Self::Idle => ("idle", None, None),
            Self::Working => ("working", None, Some(tr("작업 중", "Working"))),
            Self::Approval => (
                "blocked",
                Some("permission"),
                Some(tr("승인 대기 중", "Waiting for approval")),
            ),
            Self::Question => (
                "blocked",
                Some("question"),
                Some(tr("답변 대기 중", "Waiting for an answer")),
            ),
            Self::Authentication => (
                "blocked",
                Some("auth"),
                Some(tr("로그인 대기 중", "Waiting for sign-in")),
            ),
            Self::Done => ("done", None, Some(tr("응답 완료", "Response complete"))),
            Self::Error => ("error", None, Some(tr("작업 실패", "Task failed"))),
        };
        let title = STANDARD.encode(TITLE);
        let mut report = format!("\x1b]7501;state={status}:app=devezvibe:title={title}");
        if let Some(kind) = kind {
            report.push_str(":kind=");
            report.push_str(kind);
        }
        if let Some(message) = message {
            report.push_str(":msg=");
            STANDARD.encode_string(message, &mut report);
        }
        report.push('\x07');
        report
    }
}

pub(crate) struct Reporter {
    enabled: bool,
    last: Option<Activity>,
    resume: Option<ResumeReporter>,
}

impl Reporter {
    pub(crate) fn new() -> Self {
        let enabled = !cfg!(test) && is_rex_terminal();
        Self {
            enabled,
            last: None,
            resume: if enabled { ResumeReporter::new() } else { None },
        }
    }

    pub(crate) fn sync(&mut self, activity: Activity, out: &mut impl Write) {
        if !self.enabled || self.last == Some(activity) {
            return;
        }

        let mut report = activity.report();
        if self.last.is_none() {
            report.insert_str(0, &format!("\x1b]2;{TITLE}\x07"));
        }
        if out.write_all(report.as_bytes()).is_ok() && out.flush().is_ok() {
            self.last = Some(activity);
        }
    }

    pub(crate) fn sync_resume(&mut self, session: &str, cwd: &str, out: &mut impl Write) {
        if let Some(resume) = &mut self.resume {
            resume.sync(session, cwd, out);
        }
    }
}

struct ResumeReporter {
    executable: String,
    token: &'static str,
    last: Option<(String, String)>,
}

impl ResumeReporter {
    fn new() -> Option<Self> {
        if std::env::var_os("DEVEZCODE_ROOM_ID").is_some() {
            return None;
        }
        let token = RESUME_TOKEN.get()?;
        let executable = crate::plain_windows_path(std::env::current_exe().ok()?)
            .into_os_string()
            .into_string()
            .ok()?;
        valid_resume_path(&executable).then_some(Self {
            executable,
            token,
            last: None,
        })
    }

    fn sync(&mut self, session: &str, cwd: &str, out: &mut impl Write) {
        let target = (crate::looks_like_thread_id(session)
            && session.len() <= 128
            && session
                .as_bytes()
                .first()
                .is_some_and(u8::is_ascii_alphanumeric)
            && session
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_:-".contains(&c))
            && valid_resume_path(cwd))
            .then_some((session, cwd));
        if self.last.as_ref().map(|(id, dir)| (id.as_str(), dir.as_str())) == target {
            return;
        }
        let Ok(time) = SystemTime::now().duration_since(UNIX_EPOCH) else {
            return;
        };
        let mut body = format!("pid={}:time={}", std::process::id(), time.as_secs());
        if let Some((id, dir)) = target {
            body.push_str(":argv=");
            STANDARD.encode_string(&self.executable, &mut body);
            body.push(',');
            STANDARD.encode_string("--resume", &mut body);
            body.push(',');
            STANDARD.encode_string(id, &mut body);
            body.push_str(":cwd=");
            STANDARD.encode_string(dir, &mut body);
        } else {
            body.push_str(":clear=1");
        }
        let mut digest = Context::new(&SHA256);
        digest.update(body.as_bytes());
        digest.update(b":");
        digest.update(self.token.as_bytes());
        body.push_str(":mac=");
        for byte in digest.finish().as_ref() {
            let _ = write!(body, "{byte:02x}");
        }
        if write!(out, "\x1b]7577;{body}\x07").is_ok() && out.flush().is_ok() {
            self.last = target.map(|(id, dir)| (id.to_owned(), dir.to_owned()));
        }
    }
}

fn valid_resume_path(path: &str) -> bool {
    Path::new(path).is_absolute() && !path.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_reports_only_changed_activity_with_program_identity_and_blocked_kind() {
        let mut reporter = Reporter {
            enabled: true,
            last: None,
            resume: None,
        };
        let mut bytes = Vec::new();
        reporter.sync(Activity::Approval, &mut bytes);
        reporter.sync(Activity::Approval, &mut bytes);
        reporter.sync(Activity::Done, &mut bytes);
        let output = String::from_utf8(bytes).unwrap();
        let reports: Vec<_> = output.split_terminator('\x07').collect();
        assert_eq!(reports.len(), 3);
        assert_eq!(reports[0], "\x1b]2;⚡ Devez Vibe");
        assert!(reports[1].starts_with("\x1b]7501;state=blocked:app=devezvibe:"));
        assert!(reports[1].contains(":kind=permission:msg="));
        assert!(reports[2].starts_with("\x1b]7501;state=done:app=devezvibe:"));
        assert!(!reports[2].contains(":kind="));
    }

    #[test]
    fn rex_resume_replaces_the_session_and_clears_an_empty_pane() {
        #[cfg(windows)]
        let cwd = r"C:\projects";
        #[cfg(not(windows))]
        let cwd = "/projects";
        let executable = Path::new(cwd).join("dvz").to_str().unwrap().to_owned();
        let mut reporter = ResumeReporter {
            executable: executable.clone(),
            token: "fake-rex-token-used-for-test",
            last: None,
        };
        let mut output = Vec::new();
        let first_id = "claude:48dcd3ed-c075-4963-b2bb-432c83884b17";
        let second_id = "ses_1234";
        reporter.sync("", cwd, &mut output);
        reporter.sync(first_id, cwd, &mut output);
        reporter.sync(first_id, cwd, &mut output);
        reporter.sync(second_id, cwd, &mut output);
        reporter.sync("", cwd, &mut output);

        let output = String::from_utf8(output).unwrap();
        let reports: Vec<_> = output.split_terminator('\x07').collect();
        assert_eq!(reports.len(), 3);
        for (report, id) in reports.iter().zip([first_id, second_id]) {
            let argv = report.split_once(":argv=").unwrap().1.split(':').next().unwrap();
            let decoded: Vec<_> = argv
                .split(',')
                .map(|arg| STANDARD.decode(arg).unwrap())
                .collect();
            assert_eq!(decoded, [executable.as_bytes(), b"--resume", id.as_bytes()]);
            assert!(report.contains(&format!(":cwd={}:", STANDARD.encode(cwd))));
        }
        assert!(reports[2].contains(":clear=1:mac="));
        assert!(!output.contains(reporter.token));
    }
}
