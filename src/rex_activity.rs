use std::io::{IsTerminal, Write, stdout};
use std::process::{Command, Stdio};

use base64::{Engine as _, engine::general_purpose::STANDARD};

use crate::language::tr;

const TITLE: &str = "⚡ Devez Vibe";

pub(crate) fn is_rex_terminal() -> bool {
    std::env::var("TERM_PROGRAM").as_deref() == Ok("rex")
        && std::env::var_os("REX_BLOCK").is_some_and(|block| !block.is_empty())
        && stdout().is_terminal()
}

pub(crate) fn ios_displays_terminal() -> bool {
    let Some(block) = std::env::var_os("REX_BLOCK") else {
        return false;
    };
    #[cfg(windows)]
    let mut command = {
        let Some(bin) = std::env::var_os("REX_BIN_DIR").map(std::path::PathBuf::from) else {
            return false;
        };
        if !bin.is_absolute() {
            return false;
        }
        Command::new(bin.join("rex.exe"))
    };
    #[cfg(not(windows))]
    let mut command = Command::new("rex");
    crate::child_process::isolate_launcher(&mut command);
    command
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
                    and client.info and client.info.kind == 'app' and client.info.platform == 'ios' then
                    return 'ios'
                end
            end
            return false
        "#])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        // Rex serializes a bare true result as null.
        .is_ok_and(|output| output.status.success() && output.stdout.trim_ascii() == b"\"ios\"")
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
}

impl Reporter {
    pub(crate) fn new() -> Self {
        Self {
            enabled: !cfg!(test) && is_rex_terminal(),
            last: None,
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rex_reports_only_changed_activity_with_program_identity_and_blocked_kind() {
        let mut reporter = Reporter {
            enabled: true,
            last: None,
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
}
