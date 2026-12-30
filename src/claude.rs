use std::{
    collections::{HashMap, VecDeque},
    env,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex as StdMutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{Mutex, mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

use crate::{app_server::{PendingMap, PendingRequest, ServerEvent}, language::tr};

/// `/api`로 켠 API 키. 브리지는 요청마다 받은 값으로 다음 CLI의 `ANTHROPIC_API_KEY`를 정한다.
static SERVED_API_KEY: std::sync::LazyLock<StdMutex<Option<String>>> =
    std::sync::LazyLock::new(|| StdMutex::new(crate::state::saved_claude_api_key()));

pub fn set_served_api_key(key: Option<String>) {
    *SERVED_API_KEY.lock().expect("Claude API key mutex") = key;
}

/// 브리지가 죽지 않고 응답만 멈추면 요청이 영원히 매달려 스피너만 남는다.
/// 세션 시작이나 큰 전사 복원도 이보다 오래 걸리지는 않으므로, 넘기면
/// 멈춘 것으로 보고 사용자에게 알린다. 한도 대기는 턴 알림으로 오가므로
/// 이 대기에 걸리지 않는다.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(600);
#[cfg(windows)]
const CURSOR_GUARD: &str = "DEVEZ_CURSOR_GUARD";

#[derive(Clone)]
pub struct ClaudeClient {
    outbound: Arc<StdMutex<Option<mpsc::UnboundedSender<Value>>>>,
    pending: PendingMap,
    next_id: Arc<AtomicU64>,
    process: Arc<Mutex<Option<ClaudeProcess>>>,
    start_lock: Arc<Mutex<()>>,
    /// 브리지를 띄울 때마다 오른다. 요청 id에 실려 와서, 다시 뜬 브리지가 모르는
    /// 예전 요청에 응답을 보내 조용히 버려지는 일을 막는다.
    generation: Arc<AtomicU64>,
    events: mpsc::UnboundedSender<ServerEvent>,
    node_path: PathBuf,
    claude_path: PathBuf,
    bridge_path: PathBuf,
    cwd: PathBuf,
}

struct ClaudeProcess {
    child: Child,
    /// 브리지가 띄운 Claude CLI와 MCP 서버까지 함께 끝낸다.
    _job: Option<crate::child_process::BackendJob>,
    writer_task: JoinHandle<()>,
    reader_task: JoinHandle<()>,
    stderr_task: JoinHandle<()>,
}

impl ClaudeProcess {
    /// 이미 끊긴 브리지가 남긴 자원을 거둔다. `_job`이 떨어지며 브리지가 띄운
    /// Claude CLI와 MCP 서버까지 함께 끝나므로 고아 프로세스는 남지 않는다.
    async fn discard(mut self) {
        self.writer_task.abort();
        // 읽기 작업은 끝나면서 매달린 요청을 깨우고 종료를 알린다. 곧바로
        // 끊으면 그 정리가 사라져 요청이 상한까지 매달리므로 잠깐 기다린다.
        if timeout(Duration::from_secs(1), &mut self.reader_task)
            .await
            .is_err()
        {
            self.reader_task.abort();
        }
        self.stderr_task.abort();
        let _ = self.child.start_kill();
        let _ = timeout(Duration::from_secs(3), self.child.wait()).await;
    }
}

impl ClaudeClient {
    pub async fn request(&self, method: &str, mut params: Value) -> Result<Value> {
        if let Some(object) = params.as_object_mut() {
            object.insert(
                "claudePath".to_owned(),
                json!(self.claude_path.to_string_lossy()),
            );
            object.insert(
                "anthropicApiKey".to_owned(),
                json!(*SERVED_API_KEY.lock().expect("Claude API key mutex")),
            );
        }
        self.ensure_started().await?;
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (response_tx, response_rx) = oneshot::channel();
        let _request = PendingRequest::register(&self.pending, id, response_tx);
        self.send(json!({ "id": id, "method": method, "params": params }))?;
        match timeout(REQUEST_TIMEOUT, response_rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err(error))) => bail!("{method}: {error}"),
            Ok(Err(_)) => bail!(tr(
                format!("{method}: Claude SDK 응답 채널이 종료되었습니다."),
                format!("{method}: the Claude SDK response channel closed."),
            )),
            Err(_) => {
                let minutes = REQUEST_TIMEOUT.as_secs() / 60;
                bail!(tr(
                    format!("{method}: Claude SDK 브리지가 {minutes}분 동안 응답하지 않아 요청을 중단했습니다."),
                    format!("{method}: stopped the request because the Claude SDK bridge didn't answer for {minutes} minutes."),
                ))
            }
        }
    }

    pub fn respond(&self, id: Value, result: Value) -> Result<()> {
        self.ensure_current_bridge(&id)?;
        let id = claude_request_id(&id)?;
        self.send(json!({ "id": id, "result": result }))
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<()> {
        self.ensure_current_bridge(&id)?;
        let id = claude_request_id(&id)?;
        self.send(json!({
            "id": id,
            "error": { "code": code, "message": message }
        }))
    }

    /// A card from a bridge that has since exited and restarted can't be answered:
    /// the new bridge has never heard of it and would drop the reply silently.
    fn ensure_current_bridge(&self, id: &Value) -> Result<()> {
        match id.get("gen").and_then(Value::as_u64) {
            Some(generation) if generation != self.generation.load(Ordering::Relaxed) => {
                bail!(tr(
                    "Claude SDK 브리지가 다시 시작되어 이전 요청에는 응답할 수 없습니다.",
                    "The Claude SDK bridge restarted, so the earlier request can't be answered.",
                ))
            }
            _ => Ok(()),
        }
    }

    async fn ensure_started(&self) -> Result<()> {
        if self
            .outbound
            .lock()
            .expect("Claude outbound mutex")
            .is_some()
        {
            return Ok(());
        }
        let _guard = self.start_lock.lock().await;
        if self
            .outbound
            .lock()
            .expect("Claude outbound mutex")
            .is_some()
        {
            return Ok(());
        }
        // 브리지가 끊기면 outbound만 비고 프로세스 자리는 남는다. 남은 자리를
        // 치우고 다시 띄워야 앱을 재시작하지 않고도 Claude 요청을 이어간다.
        if let Some(dead) = self.process.lock().await.take() {
            dead.discard().await;
        }

        let mut command = Command::new(&self.node_path);
        command
            .arg(&self.bridge_path)
            .current_dir(&self.cwd)
            .env("DEVEZ_VIBE_VERSION", env!("CARGO_PKG_VERSION"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        // The bridge registers Devez Vibe's shared Chrome window (chrome.rs) with this command.
        if let Some(chrome) = crate::chrome::mcp_server() {
            command.env("DEVEZ_CHROME_MCP", chrome.to_string());
        }
        // Without it the computer tool leaves the Windows pointer visible (cursor_recovery.rs).
        #[cfg(windows)]
        if let Some(guard) = crate::cursor_recovery::guard_program() {
            command.env(CURSOR_GUARD, guard);
        }
        crate::child_process::isolate_backend(&mut command);
        let mut child = command.spawn().with_context(|| {
            let bridge = self.bridge_path.display();
            tr(
                format!("Claude Agent SDK 브리지를 시작하지 못했습니다: {bridge}"),
                format!("Couldn't start the Claude Agent SDK bridge: {bridge}"),
            )
        })?;
        let job = crate::child_process::adopt_browser_backend(&child);
        let stdin = child.stdin.take().context(tr("Claude SDK stdin 연결 실패", "Claude SDK stdin connection failed"))?;
        let stdout = child.stdout.take().context(tr("Claude SDK stdout 연결 실패", "Claude SDK stdout connection failed"))?;
        let stderr = child.stderr.take().context(tr("Claude SDK stderr 연결 실패", "Claude SDK stderr connection failed"))?;
        let (outbound_tx, mut outbound_rx) = mpsc::unbounded_channel::<Value>();
        *self.outbound.lock().expect("Claude outbound mutex") = Some(outbound_tx);
        let generation = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let stderr_tail = Arc::new(Mutex::new(VecDeque::with_capacity(20)));

        let writer_task = tokio::spawn(async move {
            let mut stdin = stdin;
            while let Some(message) = outbound_rx.recv().await {
                let Ok(mut encoded) = serde_json::to_vec(&message) else {
                    continue;
                };
                encoded.push(b'\n');
                if stdin.write_all(&encoded).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
            let _ = stdin.shutdown().await;
        });

        let reader_pending = Arc::clone(&self.pending);
        let reader_events = self.events.clone();
        let reader_tail = Arc::clone(&stderr_tail);
        let reader_outbound = Arc::clone(&self.outbound);
        let reader_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            loop {
                match lines.next_line().await {
                    Ok(Some(line)) if line.trim().is_empty() => continue,
                    Ok(Some(line)) => match serde_json::from_str::<Value>(&line) {
                        Ok(message) => {
                            route_message(message, &reader_pending, &reader_events, generation)
                                .await
                        }
                        Err(error) => {
                            let _ = reader_events.send(ServerEvent::ProtocolWarning(tr(
                                format!("Claude SDK JSON 해석 실패: {error}"),
                                format!("Couldn't parse Claude SDK JSON: {error}"),
                            )));
                            // A malformed question used to be discarded here, leaving
                            // Claude blocked forever while the user never saw a dialog.
                            // The bridge keeps the question and retries when it receives
                            // this explicit delivery failure.
                            if let Some(id) = recover_user_input_request_id(&line)
                                && let Some(outbound) = reader_outbound
                                    .lock()
                                    .expect("Claude outbound mutex")
                                    .as_ref()
                                    .cloned()
                            {
                                let _ = outbound.send(json!({
                                    "id": id,
                                    "error": {
                                        "code": -32700,
                                        "message": "사용자 입력 화면에 전달하지 못했습니다. 다시 시도합니다."
                                    }
                                }));
                            }
                        }
                    },
                    Ok(None) => break,
                    Err(error) => {
                        let _ = reader_events.send(ServerEvent::ProtocolWarning(tr(
                            format!("Claude SDK 출력 읽기 실패: {error}"),
                            format!("Couldn't read Claude SDK output: {error}"),
                        )));
                        break;
                    }
                }
            }
            reader_outbound
                .lock()
                .expect("Claude outbound mutex")
                .take();
            let tail = reader_tail.lock().await;
            let closed = tr(
                "Claude Agent SDK 브리지 연결이 종료되었습니다.",
                "The Claude Agent SDK bridge connection closed.",
            );
            let detail = if tail.is_empty() {
                closed.to_owned()
            } else {
                format!("{closed}\n{}", tail.iter().cloned().collect::<Vec<_>>().join("\n"))
            };
            drop(tail);
            for (_, sender) in reader_pending.lock().expect("Claude pending mutex").drain() {
                let _ = sender.send(Err(detail.clone()));
            }
            let _ = reader_events.send(ServerEvent::Closed(detail));
        });

        let stderr_buffer = Arc::clone(&stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut tail = stderr_buffer.lock().await;
                if tail.len() == 20 {
                    tail.pop_front();
                }
                tail.push_back(line);
            }
        });

        *self.process.lock().await = Some(ClaudeProcess {
            child,
            _job: job,
            writer_task,
            reader_task,
            stderr_task,
        });
        Ok(())
    }

    fn send(&self, message: Value) -> Result<()> {
        self.outbound
            .lock()
            .expect("Claude outbound mutex")
            .as_ref()
            .ok_or_else(|| {
                anyhow!(tr(
                    "Claude SDK 브리지가 시작되지 않았거나 종료되었습니다.",
                    "The Claude SDK bridge hasn't started or has exited.",
                ))
            })?
            .send(message)
            .map_err(|_| {
                anyhow!(tr("Claude SDK 브리지에 메시지를 보낼 수 없습니다.", "Can't send a message to the Claude SDK bridge."))
            })
    }
}

pub struct ClaudeServer {
    client: ClaudeClient,
    events: mpsc::UnboundedReceiver<ServerEvent>,
}

impl ClaudeServer {
    pub fn new(node_path: &Path, claude_path: &Path, cwd: &Path) -> Result<Self> {
        let bridge_path = resolve_bridge_path(cwd)?;
        let (event_tx, events) = mpsc::unbounded_channel();
        let client = ClaudeClient {
            outbound: Arc::new(StdMutex::new(None)),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            process: Arc::new(Mutex::new(None)),
            start_lock: Arc::new(Mutex::new(())),
            generation: Arc::new(AtomicU64::new(0)),
            events: event_tx,
            node_path: resolve_command(node_path),
            claude_path: resolve_command(claude_path),
            bridge_path,
            cwd: cwd.to_path_buf(),
        };
        Ok(Self { client, events })
    }

    /// The bridge's computer tool as a stdio MCP server, for a provider the bridge
    /// does not run. Windows only, as in the bridge.
    pub fn computer_mcp(&self) -> Option<Value> {
        #[cfg(windows)]
        return Some(json!({
            "name": "devez-computer",
            "command": self.client.node_path,
            "args": [self.client.bridge_path, "--computer-mcp"],
            "env": crate::cursor_recovery::guard_program()
                .map(|guard| json!({ "name": CURSOR_GUARD, "value": guard }))
                .into_iter()
                .collect::<Vec<_>>()
        }));
        #[cfg(not(windows))]
        None
    }

    pub async fn request(&self, method: &str, mut params: Value) -> Result<Value> {
        if let Some(object) = params.as_object_mut() {
            object.insert(
                "claudePath".to_owned(),
                json!(self.client.claude_path.to_string_lossy()),
            );
        }
        self.client.request(method, params).await
    }

    pub fn client(&self) -> ClaudeClient {
        self.client.clone()
    }

    pub fn respond(&self, id: Value, result: Value) -> Result<()> {
        self.client.respond(id, result)
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<()> {
        self.client.respond_error(id, code, message)
    }

    pub async fn next_event(&mut self) -> Option<ServerEvent> {
        self.events.recv().await
    }

    pub async fn shutdown(self) {
        if self
            .client
            .outbound
            .lock()
            .expect("Claude outbound mutex")
            .is_none()
        {
            return;
        }
        let _ = self.client.send(json!({
            "id": self.client.next_id.fetch_add(1, Ordering::Relaxed),
            "method": "shutdown",
            "params": {}
        }));
        self.client
            .outbound
            .lock()
            .expect("Claude outbound mutex")
            .take();
        let Some(mut process) = self.client.process.lock().await.take() else {
            return;
        };
        let _ = timeout(Duration::from_secs(2), &mut process.writer_task).await;
        if timeout(Duration::from_secs(3), process.child.wait())
            .await
            .is_err()
        {
            let _ = process.child.kill().await;
            let _ = process.child.wait().await;
        }
        process.reader_task.abort();
        process.stderr_task.abort();
    }
}

pub fn is_claude_model(model: &str) -> bool {
    model.starts_with("claude:")
        || matches!(
            model.to_ascii_lowercase().as_str(),
            "claude" | "sonnet" | "opus" | "fable" | "haiku"
        )
}

pub fn is_claude_thread(id: &str) -> bool {
    id.starts_with("claude:")
}

pub fn raw_thread_id(id: &str) -> &str {
    id.strip_prefix("claude:").unwrap_or(id)
}

pub fn visible_thread_id(id: &str) -> String {
    if is_claude_thread(id) {
        id.to_owned()
    } else {
        format!("claude:{id}")
    }
}

pub fn is_claude_request_id(id: &Value) -> bool {
    id.get("backend").and_then(Value::as_str) == Some("claude")
}

pub fn model_catalog() -> Value {
    let efforts = || {
        json!([
            { "reasoningEffort": "low" },
            { "reasoningEffort": "medium" },
            { "reasoningEffort": "high" },
            { "reasoningEffort": "xhigh" },
            { "reasoningEffort": "max" }
        ])
    };
    // Safeguard fallback only; `hidden` keeps it out of /model.
    let mut previous_opus = claude_model("claude:claude-opus-5", "Opus 5", efforts(), false);
    previous_opus["hidden"] = json!(true);
    let mut haiku = claude_model("claude:haiku", "Haiku 5.5", efforts(), false);
    haiku["supportsAutoMode"] = json!(true);
    let one_million_disabled = env::var("CLAUDE_CODE_DISABLE_1M_CONTEXT")
        .is_ok_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true"));
    // Fable 5.1/5.2, Haiku 5.5 and Opus/Sonnet 5.6 have a native 1M window.
    let native_1m = |mut model: Value| {
        model["contextWindow"] = json!(if one_million_disabled { 200_000 } else { 1_000_000 });
        model
    };
    json!({
        "data": [
            native_1m(claude_model("claude:fable", "Fable 5.2", efforts(), false)),
            native_1m(claude_model("claude:opus", "Opus 5.6", efforts(), false)),
            previous_opus,
            native_1m(claude_model("claude:sonnet", "Sonnet 5.6", efforts(), true)),
            native_1m(haiku),
            // Older versions follow every family's newest, like the bridge's order.
            // The `fable` alias now resolves to Fable 5.2, so older Fables need ids.
            native_1m(claude_model("claude:claude-fable-5-1", "Fable 5.1", efforts(), false)),
            claude_model("claude:claude-fable-5", "Fable 5", efforts(), false)
        ]
    })
}

fn claude_model(id: &str, display_name: &str, efforts: Value, is_default: bool) -> Value {
    let default_effort = efforts
        .as_array()
        .filter(|efforts| !efforts.is_empty())
        .map(|_| "high")
        .unwrap_or("");
    json!({
        "id": id,
        "model": id,
        "displayName": display_name,
        "defaultReasoningEffort": default_effort,
        "supportedReasoningEfforts": efforts,
        "isDefault": is_default,
        "supportsAutoMode": !id.ends_with("haiku"),
        "contextWindow": 200_000
    })
}

fn claude_request_id(id: &Value) -> Result<&Value> {
    id.get("id")
        .filter(|_| is_claude_request_id(id))
        .context(tr("Claude 사용자 입력 요청 id가 올바르지 않습니다.", "The Claude user input request id is invalid."))
}

/// The bridge writes host request ids before the request payload. When a
/// malformed payload cannot be decoded as JSON, recover only the generated
/// ASCII id for a user-input request so the bridge can retry it safely.
fn recover_user_input_request_id(line: &str) -> Option<&str> {
    let method = r#""method":"item/tool/requestUserInput""#;
    let prefix = line.split_once(method)?.0;
    let marker = r#""id":""#;
    let (_, after_id) = prefix.split_once(marker)?;
    let id = after_id.split_once('"')?.0;
    (!id.is_empty()
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'))
    .then_some(id)
}

async fn route_message(
    mut message: Value,
    pending: &PendingMap,
    events: &mpsc::UnboundedSender<ServerEvent>,
    generation: u64,
) {
    if let Some(id) = message.get("id").and_then(Value::as_u64)
        && (message.get("result").is_some() || message.get("error").is_some())
    {
        if let Some(sender) = pending.lock().expect("Claude pending mutex").remove(&id) {
            let response = match message.get("error") {
                Some(error) => Err(format_rpc_error(error)),
                None => Ok(message["result"].take()),
            };
            let _ = sender.send(response);
        }
        return;
    }
    let params = message.get_mut("params").map(Value::take).unwrap_or_default();
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        let _ = events.send(ServerEvent::ProtocolWarning(
            tr("method 없는 Claude SDK 메시지를 무시했습니다.", "Ignored a Claude SDK message without a method.")
                .to_owned(),
        ));
        return;
    };
    match message.get("id") {
        Some(id) => {
            let _ = events.send(ServerEvent::Request {
                id: json!({ "backend": "claude", "id": id, "gen": generation }),
                method: method.to_owned(),
                params,
            });
        }
        None => {
            let _ = events.send(ServerEvent::Notification {
                method: method.to_owned(),
                params,
            });
        }
    }
}

fn format_rpc_error(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or(tr("알 수 없는 Claude SDK 오류", "Unknown Claude SDK error"));
    match error.get("code").and_then(Value::as_i64) {
        Some(code) => format!("{message} ({code})"),
        None => message.to_owned(),
    }
}

pub(crate) fn resolve_bridge_path(cwd: &Path) -> Result<PathBuf> {
    if let Some(path) = env::var_os("DEVEZ_VIBE_CLAUDE_BRIDGE").map(PathBuf::from)
        && path.is_file()
    {
        return Ok(path);
    }
    let mut candidates = Vec::new();
    if let Ok(executable) = env::current_exe()
        && let Some(package_root) = executable.parent().and_then(Path::parent)
    {
        candidates.push(
            package_root
                .join("bridge")
                .join("claude-agent-sdk-bridge.mjs"),
        );
    }
    candidates.push(
        cwd.join("npm")
            .join("bridge")
            .join("claude-agent-sdk-bridge.mjs"),
    );
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("npm")
            .join("bridge")
            .join("claude-agent-sdk-bridge.mjs"),
    );
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .context(tr("Claude Agent SDK 브리지 파일을 찾을 수 없습니다.", "Can't find the Claude Agent SDK bridge file."))
}

fn resolve_command(command: &Path) -> PathBuf {
    if command.components().count() > 1 || command.exists() {
        return command.to_path_buf();
    }
    let Some(path) = env::var_os("PATH") else {
        return command.to_path_buf();
    };
    #[cfg(windows)]
    let extensions = [".exe", ".cmd", ".bat", ".com"];
    #[cfg(not(windows))]
    let extensions = [""];
    for directory in env::split_paths(&path) {
        for extension in extensions {
            let candidate = directory.join(format!("{}{extension}", command.to_string_lossy()));
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    command.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(windows)]
    fn computer_mcp_points_at_the_bridge_mode_that_serves_it() {
        let server = ClaudeServer::new(Path::new("node"), Path::new("claude"), Path::new(".")).unwrap();
        let computer = server.computer_mcp().unwrap();
        let bridge = std::fs::read_to_string(computer["args"][0].as_str().unwrap()).unwrap();
        assert_eq!(computer["args"][1], "--computer-mcp");
        assert!(bridge.contains(r#"process.argv.includes("--computer-mcp")"#));
        assert_eq!(computer["env"][0]["name"], CURSOR_GUARD);
        assert!(bridge.contains(CURSOR_GUARD));
        // Not dvz.exe, or ending every dvz.exe at once would end the guard too.
        let guard = Path::new(computer["env"][0]["value"].as_str().unwrap());
        assert!(guard.is_file() && guard.ends_with("devez-cursor-guard.exe"), "{guard:?}");
    }

    #[test]
    fn claude_identifiers_are_namespaced() {
        assert!(is_claude_model("claude:sonnet"));
        assert!(is_claude_model("sonnet"));
        assert_eq!(visible_thread_id("123"), "claude:123");
        assert_eq!(raw_thread_id("claude:123"), "123");
    }

    #[test]
    fn bridge_forwards_claude_permission_prompts_instead_of_auto_allowing_them() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("Forward every such request to the host"));
        assert!(!bridge.contains("if (!permission.matchedAskRule && !planApproval)"));
    }

    #[test]
    fn bridge_verifies_auto_without_permission_bypass() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("const PREFERRED_PERMISSION_MODE = \"auto\""));
        assert!(!bridge.contains("allowDangerouslySkipPermissions: true"));
        assert!(bridge.contains("withSessionQuery(session, (query) => query.setPermissionMode(PREFERRED_PERMISSION_MODE))"));
        // Session start, and the way back from a model without auto mode.
        assert_eq!(bridge.matches("await applyPermissionMode(session);").count(), 2);
        assert!(bridge.contains("await followModelPermissionMode(session, params.model);"));
        assert!(!bridge.contains("claude/permissionMode/rejected"));
    }

    #[tokio::test]
    #[ignore = "실제 Claude SDK 초기화와 로그인 필요"]
    async fn live_claude_auto_permission_mode() {
        let cwd = std::env::current_dir().unwrap();
        let server = ClaudeServer::new(Path::new("node"), Path::new("claude"), &cwd).unwrap();
        let result = async {
            let opened = timeout(Duration::from_secs(60), server.request("session/start", json!({
                "cwd": std::env::temp_dir(), "model": "claude:sonnet", "permissionMode": "bypassPermissions"
            }))).await.unwrap()?;
            let id = opened["id"].clone();
            let actual = server.request("session/permissionMode", json!({"sessionId": id})).await?;
            assert_eq!(actual["permissionMode"], "auto");
            server.request("session/resume", json!({"sessionId": id, "model": "claude:sonnet"})).await?;
            let resumed = server.request("session/permissionMode", json!({"sessionId": id})).await?;
            assert_eq!(resumed["permissionMode"], "auto");
            Ok::<(), anyhow::Error>(())
        }.await;
        server.shutdown().await;
        result.unwrap();
    }

    #[tokio::test]
    #[ignore = "실제 Claude SDK와 모델 호출·로그인 필요"]
    async fn live_claude_released_session_restores_saved_turn() {
        use std::time::{SystemTime, UNIX_EPOCH};

        let cwd = std::env::current_dir().unwrap();
        let marker = format!(
            "DVZRELEASE{}",
            SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos()
        );
        let trial_dir = std::env::temp_dir().join(&marker);
        std::fs::create_dir_all(&trial_dir).unwrap();
        let mut server = ClaudeServer::new(Path::new("node"), Path::new("claude"), &cwd).unwrap();
        let result = timeout(Duration::from_secs(180), async {
            let opened = server.request("session/start", json!({
                "cwd": trial_dir, "model": "claude:sonnet"
            })).await?;
            let mut id = opened["id"].clone();
            server.request("session/prompt", json!({
                "sessionId": id, "model": "claude:sonnet",
                "input": [{ "type": "text", "text": format!("도구를 쓰지 말고 {marker}만 그대로 답하세요.") }]
            })).await?;
            let mut answer = String::new();
            loop {
                let event = server.next_event().await.context("실제 Claude 연결 종료")?;
                let ServerEvent::Notification { method, params } = event else { continue; };
                if method == "claude/session/rebound" {
                    if let Some(recorded) = params.get("newThreadId").and_then(Value::as_str) {
                        id = json!(raw_thread_id(recorded));
                    }
                }
                if method == "item/completed"
                    && params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage")
                {
                    answer.push_str(params.pointer("/item/text").and_then(Value::as_str).unwrap_or_default());
                }
                if method == "turn/completed" {
                    anyhow::ensure!(params.pointer("/turn/error").is_none_or(Value::is_null), "실제 Claude 턴 실패: {params}");
                    break;
                }
            }
            anyhow::ensure!(answer.contains(&marker), "실제 모델 답변에 검증값이 없음");
            timeout(Duration::from_secs(20), async {
                loop {
                    let reply = server.request("session/release", json!({ "sessionId": id })).await?;
                    if reply.get("released") == Some(&json!(true)) {
                        return Ok::<(), anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }).await.context("실제 연결 해제 대기 시간 초과")??;
            let status = server.request("session/turnStatus", json!({ "sessionId": id })).await?;
            anyhow::ensure!(status.get("known") == Some(&json!(false)), "해제 뒤 연결이 남음: {status}");
            let resumed = server.request("session/resume", json!({
                "sessionId": id, "cwd": trial_dir, "model": "claude:sonnet"
            })).await?;
            let history = server.request("session/history", json!({
                "sessionId": resumed["id"], "cwd": trial_dir
            })).await?;
            let restored_answer = history.get("data").and_then(Value::as_array)
                .into_iter().flatten()
                .flat_map(|turn| turn.get("items").and_then(Value::as_array).into_iter().flatten())
                .any(|item| item.get("type").and_then(Value::as_str) == Some("agentMessage")
                    && item.get("text").and_then(Value::as_str).is_some_and(|text| text.contains(&marker)));
            anyhow::ensure!(restored_answer, "해제 뒤 저장된 모델 답변이 복원되지 않음");
            println!("실제 Claude 연결 해제와 저장 대화 재개 검증 통과");
            Ok::<(), anyhow::Error>(())
        }).await;
        server.shutdown().await;
        result.expect("실제 연결·재개 검증 시간 초과").unwrap();
    }

    /// 패널에서 끌어낸 인용은 사용자 글자와 별개의 조각으로 나간다. 브리지가 그
    /// 조각을 따로 실어 보내는지, 모델이 그 안의 값을 읽는지 실제로 확인한다.
    #[tokio::test]
    #[ignore = "실제 Claude SDK 초기화와 로그인 필요"]
    async fn live_claude_carries_a_diff_selection_beside_the_prompt() {
        use crossterm::event::{KeyCode, KeyEvent};
        use std::time::{SystemTime, UNIX_EPOCH};

        let cwd = std::env::current_dir().unwrap();
        let mut server = ClaudeServer::new(Path::new("node"), Path::new("claude"), &cwd).unwrap();
        let result = async {
            let opened = timeout(
                Duration::from_secs(60),
                server.request(
                    "session/start",
                    json!({ "cwd": std::env::temp_dir(), "model": "claude:sonnet" }),
                ),
            )
            .await
            .unwrap()?;
            let id = opened["id"].clone();
            let mut state = crate::state::AppState::new(
                visible_thread_id(id.as_str().unwrap()),
                std::env::temp_dir().to_string_lossy().into(),
                "시험".into(),
                Vec::new(),
                "claude:sonnet",
                None,
            );
            let token = format!(
                "ZQX{}",
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            );
            assert!(state.set_diff_reference(format!("let rune = \"{token}\";")));
            state.handle_paste(
                "인용된 줄에 들어 있는 값을 그대로 한 번만 적으세요. 도구는 쓰지 마세요.",
            );
            let crate::state::Action::Submit(text) =
                state.handle_key(KeyEvent::from(KeyCode::Enter))
            else {
                panic!("프롬프트가 나가야 한다");
            };
            let input = state.turn_input(text);
            assert_eq!(input.len(), 2, "인용이 별도 조각으로 서지 않음: {input:?}");
            server
                .request(
                    "session/prompt",
                    json!({ "sessionId": id, "input": input, "model": "claude:sonnet" }),
                )
                .await?;
            let mut answer = String::new();
            loop {
                let event = timeout(Duration::from_secs(180), server.next_event())
                    .await
                    .expect("실제 모델 응답 시간 초과")
                    .expect("Connection closed");
                let ServerEvent::Notification { method, params } = event else {
                    continue;
                };
                if method == "item/completed"
                    && params.pointer("/item/type").and_then(Value::as_str) == Some("agentMessage")
                {
                    answer.push_str(params.pointer("/item/text").and_then(Value::as_str).unwrap_or_default());
                }
                if method == "turn/completed" {
                    break;
                }
            }
            assert!(answer.contains(&token), "모델이 인용된 값을 읽지 못함: {answer}");
            println!("검증 통과: claude:sonnet 인용 조각 전송과 모델 인식");
            Ok::<(), anyhow::Error>(())
        }
        .await;
        server.shutdown().await;
        result.unwrap();
    }

    /// 끊긴 브리지 자리가 남아 있어도 다음 요청이 새로 띄우는지 본다. 시작에
    /// 실패한 오류가 나오면 재시작을 요구하는 대신 재기동을 시도한 것이다.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_dead_bridge_starts_again_instead_of_asking_for_a_restart() {
        let client = ClaudeClient {
            outbound: Arc::new(StdMutex::new(None)),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            process: Arc::new(Mutex::new(None)),
            start_lock: Arc::new(Mutex::new(())),
            generation: Arc::new(AtomicU64::new(0)),
            events: mpsc::unbounded_channel().0,
            node_path: PathBuf::from("devez-vibe-없는-node"),
            claude_path: PathBuf::from("claude"),
            bridge_path: PathBuf::from("bridge.mjs"),
            cwd: env::temp_dir(),
        };
        let mut child = Command::new("cmd").args(["/c", "exit"]).spawn().unwrap();
        let _ = child.wait().await;
        *client.process.lock().await = Some(ClaudeProcess {
            child,
            _job: None,
            writer_task: tokio::spawn(async {}),
            reader_task: tokio::spawn(async {}),
            stderr_task: tokio::spawn(async {}),
        });

        let error = client.ensure_started().await.unwrap_err().to_string();

        assert!(error.contains("시작하지 못했습니다"), "재기동을 시도해야 한다: {error}");
        assert!(client.process.lock().await.is_none(), "끊긴 자리는 치운다");
    }

    /// 브리지가 살아 있는 채로 응답만 멈추면 요청을 끊고 알린다. 시간을 멈춘
    /// 검사라 실제로 상한만큼 기다리지 않는다.
    #[tokio::test(start_paused = true)]
    async fn a_silent_bridge_ends_the_request_instead_of_hanging() {
        let (outbound, _inbox) = mpsc::unbounded_channel();
        let client = ClaudeClient {
            outbound: Arc::new(StdMutex::new(Some(outbound))),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            process: Arc::new(Mutex::new(None)),
            start_lock: Arc::new(Mutex::new(())),
            generation: Arc::new(AtomicU64::new(0)),
            events: mpsc::unbounded_channel().0,
            node_path: PathBuf::from("node"),
            claude_path: PathBuf::from("claude"),
            bridge_path: PathBuf::from("bridge.mjs"),
            cwd: env::temp_dir(),
        };

        let error = client
            .request("session/start", json!({}))
            .await
            .unwrap_err()
            .to_string();

        assert!(error.contains("응답하지 않아"), "{error}");
        assert!(
            client.pending.lock().expect("Claude pending mutex").is_empty(),
            "끊은 요청은 대기 목록에 남기지 않는다"
        );
    }

    /// 브리지가 다시 뜬 뒤에는 예전 카드에 응답해도 새 브리지가 모르는 요청이라
    /// 조용히 버려진다. 보내지 않고 오류로 알려야 한다.
    #[test]
    fn a_card_from_a_restarted_bridge_cannot_be_answered() {
        let (outbound, mut inbox) = mpsc::unbounded_channel();
        let client = ClaudeClient {
            outbound: Arc::new(StdMutex::new(Some(outbound))),
            pending: Arc::new(StdMutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            process: Arc::new(Mutex::new(None)),
            start_lock: Arc::new(Mutex::new(())),
            generation: Arc::new(AtomicU64::new(2)),
            events: mpsc::unbounded_channel().0,
            node_path: PathBuf::from("node"),
            claude_path: PathBuf::from("claude"),
            bridge_path: PathBuf::from("bridge.mjs"),
            cwd: env::temp_dir(),
        };
        let stale = json!({ "backend": "claude", "id": "claude-host-a-1", "gen": 1 });
        let current = json!({ "backend": "claude", "id": "claude-host-b-1", "gen": 2 });

        assert!(client.respond(stale.clone(), json!({})).is_err());
        assert!(client.respond_error(stale, -1, "x").is_err());
        assert!(inbox.try_recv().is_err(), "예전 요청 응답은 브리지로 나가지 않는다");
        client.respond(current, json!({})).unwrap();
        assert_eq!(inbox.try_recv().unwrap()["id"], "claude-host-b-1");
    }

    /// 계정·플러그인 조회가 CLI에서 멈추면 브리지 요청도 끝나지 않는다.
    #[test]
    fn bridge_bounds_claude_cli_lookups() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("const CLAUDE_COMMAND_TIMEOUT = 60_000;"));
        assert!(bridge.contains("}, deadlineMs);"));
        // 설치와 마켓플레이스 갱신은 저장소를 받아 오므로 조회 상한으로 끊지 않는다.
        assert!(bridge.contains("const CLAUDE_INSTALL_TIMEOUT = 480_000;"));
        assert!(bridge.contains("await runClaudeCommand(params, [\"plugin\", \"install\", id, \"--scope\", \"user\"], CLAUDE_INSTALL_TIMEOUT);"));
        assert!(bridge.contains("await runCommandTimeoutSelfTest();"));
    }

    /// 합류할 턴이 사라진 이어 말하기는 새 턴이 된다. 그때 역할의 쓰기 제한과
    /// 고른 추론 수준이 조용히 풀리면 읽기 전용 역할이 저장소를 고칠 수 있다.
    #[test]
    fn a_reopened_turn_keeps_the_role_limit_and_effort() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains(r#"if ("toolPolicy" in params) {"#));
        assert!(bridge.contains("params.effort ?? session.effort"));
    }

    /// 다시 뜬 브리지가 예전 질문과 같은 번호를 쓰면 새 질문이 사라진다.
    #[test]
    fn bridge_question_ids_differ_between_runs() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("const HOST_REQUEST_RUN ="));
        assert!(bridge.contains("`claude-host-${HOST_REQUEST_RUN}-${nextHostRequest++}`"));
    }

    #[test]
    fn malformed_user_input_request_recovers_only_the_safe_bridge_id() {
        let line = r#"{"id":"claude-host-42","method":"item/tool/requestUserInput","params":{"payload":"\u12"}}"#;
        assert_eq!(recover_user_input_request_id(line), Some("claude-host-42"));
        // 실행마다 붙는 접두도 안전한 문자만 쓴다.
        let with_run = r#"{"id":"claude-host-k3f9a1-42","method":"item/tool/requestUserInput"}"#;
        assert_eq!(
            recover_user_input_request_id(with_run),
            Some("claude-host-k3f9a1-42")
        );
        assert_eq!(
            recover_user_input_request_id(r#"{"id":"42","method":"turn/start"}"#),
            None
        );
        assert_eq!(
            recover_user_input_request_id(
                r#"{"id":"not safe!","method":"item/tool/requestUserInput"}"#
            ),
            None
        );
    }

    #[test]
    fn model_catalog_uses_existing_model_shape() {
        let catalog = model_catalog();
        let models = catalog.get("data").and_then(Value::as_array).unwrap();
        assert_eq!(models.len(), 7);
        assert_eq!(
            models
                .iter()
                .filter_map(|model| model.get("model").and_then(Value::as_str))
                .collect::<Vec<_>>(),
            [
                "claude:fable",
                "claude:opus",
                "claude:claude-opus-5",
                "claude:sonnet",
                "claude:haiku",
                "claude:claude-fable-5-1",
                "claude:claude-fable-5"
            ]
        );
        assert!(
            models
                .iter()
                .all(|model| model.get("model").and_then(Value::as_str) != Some("claude:default"))
        );
        assert_eq!(
            models
                .iter()
                .filter_map(|model| model.get("displayName").and_then(Value::as_str))
                .collect::<Vec<_>>(),
            [
                "Fable 5.2",
                "Opus 5.6",
                "Opus 5",
                "Sonnet 5.6",
                "Haiku 5.5",
                "Fable 5.1",
                "Fable 5"
            ]
        );
        assert_eq!(
            models
                .iter()
                .find(|model| model.get("isDefault").and_then(Value::as_bool) == Some(true))
                .and_then(|model| model.get("model"))
                .and_then(Value::as_str),
            Some("claude:sonnet")
        );
        let haiku = models
            .iter()
            .find(|model| model.get("model").and_then(Value::as_str) == Some("claude:haiku"))
            .unwrap();
        assert_eq!(
            haiku["supportedReasoningEfforts"],
            json!([
                { "reasoningEffort": "low" },
                { "reasoningEffort": "medium" },
                { "reasoningEffort": "high" },
                { "reasoningEffort": "xhigh" },
                { "reasoningEffort": "max" }
            ])
        );
        assert_eq!(haiku["supportsAutoMode"], json!(true));
        let one_million_disabled = env::var("CLAUDE_CODE_DISABLE_1M_CONTEXT")
            .is_ok_and(|value| matches!(value.to_ascii_lowercase().as_str(), "1" | "true"));
        let window = json!(if one_million_disabled { 200_000 } else { 1_000_000 });
        assert_eq!(
            models
                .iter()
                .map(|model| &model["contextWindow"])
                .collect::<Vec<_>>(),
            [
                &window,
                &window,
                &json!(200_000),
                &window,
                &window,
                &window,
                &json!(200_000)
            ]
        );
    }

    #[test]
    fn bridge_uses_the_latest_assistant_request_for_context_usage() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(
            bridge.contains("session.lastContextUsage = tokenBreakdown(message.message?.usage)")
        );
        assert!(bridge.contains("last: session.lastContextUsage"));
        assert!(!bridge.contains("last: totals"));
    }

    #[test]
    fn bridge_reports_context_usage_as_soon_as_compaction_ends() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("noteCompactBoundary(session, message.compact_metadata)"));
        assert!(bridge.contains("const post = Number(metadata?.post_tokens);"));
        assert!(bridge.contains("function noteCompactBoundary(session, metadata)"));
    }

    /// The SDK's own reader walks the parentUuid chain, which a compaction
    /// boundary breaks, so a resumed session would lose everything said before
    /// the last compact. History has to come from the transcript file itself.
    #[test]
    fn bridge_restores_history_from_the_transcript_file_across_compactions() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("function transcriptEntries(raw, sidechain = false)"));
        assert!(bridge.contains("async function sessionMessages(id, cwd)"));
        assert!(bridge.contains("const messages = await sessionMessages(id, params.cwd);"));
        assert!(bridge.contains("Claude compacted transcript self-test failed"));
    }

    /// A resumed transcript may name a model the general catalog no longer
    /// lists (Fable 5 after Fable 5.1 shipped). Left alone, the host cannot
    /// select it and the next prompt moves the session onto the host default.
    #[test]
    fn bridge_keeps_a_resumed_session_in_its_model_family() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("function familyCapabilities(models, model)"));
        assert!(bridge.contains("function cachedCatalogValues(params)"));
        assert!(bridge.contains("await agentQuery.setModel(successor.value);"));
        assert!(bridge.contains("Claude model successor self-test failed"));
    }

    /// On Windows the SDK bundle stays the default, but an installed Claude Code
    /// that is a real executable and strictly newer takes over, so updating
    /// Claude Code alone surfaces new models.
    #[test]
    fn bridge_prefers_a_newer_installed_claude_code_on_windows() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("function prefersInstalledCli(executable, installedVersion, bundledVersion)"));
        assert!(bridge.contains("async function ensureClaudeExecutableChoice(params)"));
        assert!(bridge.contains("if (externalCliChoices.get(executable) === true) options.pathToClaudeCodeExecutable = executable;"));
        assert!(bridge.contains("Claude installed CLI preference self-test failed"));
    }

    #[test]
    fn bridge_reads_the_current_claude_account_without_a_session() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("method === \"account/read\""));
        assert!(bridge.contains("[\"auth\", \"status\", \"--json\"]"));
    }

    #[test]
    fn bridge_filters_local_commands_and_restores_each_turn_model() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("isInternalHistoryText(message, userText)"));
        assert!(bridge.contains("\"command-name\""));
        assert!(bridge.contains("\"local-command-caveat\""));
        assert!(bridge.contains("\"bash-input\""));
        assert!(bridge.contains("\"task-notification\""));
        assert!(bridge.contains("\"system-reminder\""));
        assert!(bridge.contains("\"command-message\""));
        assert!(bridge.contains("stripInternalTags(blocks.filter((block) => block.type === \"text\").map((block) => stripHandoff("));
        assert!(bridge.contains("isCompactSummary(message, text)"));
        assert!(bridge.contains("message.isCompactSummary === true"));
        assert!(bridge.contains("[Request interrupted by user\""));
        assert!(bridge.contains("message.message?.model === \"<synthetic>\""));
        assert!(bridge.contains("prompt.model = turn.model"));
    }

    #[test]
    fn bridge_restores_tasks_and_only_resets_an_explicit_new_plan() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("function historyState(messages,"));
        assert!(bridge.contains("const { turns } = historyState(added, history);"));
        assert!(bridge.contains("session.tasks = recordResumeHistory(id, messages, version);"));
        assert!(bridge.contains("const { tasks, turns } = historyState(messages);"));
        assert!(bridge.contains("if (numberedTaskIndex(subject) === 1) tasks.clear();"));
        assert!(bridge.contains(
            "applyTaskUpdate(session.tasks, input, turnId, () => emitPlan(session), Date.now());"
        ));
        // A restored plan totals to zero unless the step times ride with it.
        assert!(bridge.contains("elapsedMs: task.elapsedMs ?? null,"));
        assert!(bridge.contains("function messageTime(message)"));
        assert!(bridge.contains("session.tasks = latestTaskPlan(session.tasks);"));
        assert!(
            bridge.contains(
                "every skipped predecessor and the target itself pass through in_progress"
            )
        );
        // 정상 종료 턴에서만 남은 진행 중 작업을 완료로 맞춘다.
        assert!(bridge.contains("if (turn.status === \"completed\") completeLingeringTasks(session, Date.now());"));
    }

    #[test]
    fn bridge_enables_latest_claude_task_and_interrupt_contracts() {
        let package: Value =
            serde_json::from_str(include_str!("../npm/package.json")).expect("npm package");
        let lock: Value =
            serde_json::from_str(include_str!("../npm/package-lock.json")).expect("npm lock");
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert_eq!(
            package
                .pointer("/dependencies/@anthropic-ai~1claude-agent-sdk")
                .and_then(Value::as_str),
            Some("0.3.358")
        );
        assert_eq!(
            lock.pointer("/packages//dependencies/@anthropic-ai~1claude-agent-sdk")
                .and_then(Value::as_str),
            Some("0.3.358")
        );
        assert!(bridge.contains(
            "const CLAUDE_TASK_TOOLS = [\"TaskCreate\", \"TaskGet\", \"TaskUpdate\", \"TaskList\"]"
        ));
        assert!(bridge.contains("allowedTools: [...CLAUDE_TASK_TOOLS]"));
        assert!(bridge.contains("perTaskStopAffordance: true"));
        // 2.1.337부터 자동 모드 검사 불가가 SDK 실행 오류로 끝나므로 기존 거절 동작을 유지한다.
        assert!(bridge.contains("CLAUDE_CODE_DISABLE_UNCHECKED_ACTIONS_ERROR: \"1\""));
        // 2.1.339 순정처럼 검사하지 못한 작업은 거절 대신 묻고, SDK 0.3.346의 설정 전달 경고를 막는다.
        assert!(bridge.contains("askWhenAutoModeCannotCheck: true"));
        assert!(bridge.contains("settingsDelivery: \"argv\""));
        // A read-only role turn is enforced by a PreToolUse hook that reads the
        // policy the host sends with each prompt, whatever the permission mode.
        assert!(bridge.contains("PreToolUse: [{ onFailure: \"block\", hooks: [(input) => toolPolicyHook(currentId(), input)] }]"));
        assert!(bridge.contains("session.toolPolicy = "));
        assert!(bridge.contains("permissionDecision: asks ? \"ask\" : \"deny\""));
        assert!(bridge.contains("if (CLAUDE_TASK_TOOLS.includes(name))"));
        assert!(bridge.contains("[\"TaskGet\", \"TaskList\", \"AskUserQuestion\"]"));
    }

    #[test]
    fn bridge_renumbers_tasks_from_one_and_never_sends_an_empty_plan() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        // 모델이 붙인 누적 번호를 떼고 지금 보여줄 목록 기준으로 다시 매긴다.
        assert!(bridge.contains(".replace(/^\\d+[.)]\\s*/, \"\")"));
        assert!(bridge.contains("return `${index + 1}. ${text || \"작업\"}`;"));
        // 계획 카드가 이유 없이 사라지지 않도록 빈 목록은 알리지 않고 직전 목록을 지킨다.
        assert!(bridge.contains("if (session.tasks.size === 0) return;"));
    }

    #[test]
    fn bridge_tracks_foreground_and_background_subagent_lifecycles() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(
            bridge.contains("if (SUBAGENT_TOOLS.includes(name)) startSubagent(session, block);")
        );
        assert!(bridge.contains("recordSubagentMessage(session, message)"));
        // The artifact row under the status line listens for this method name.
        assert!(bridge.contains("notify(\"turn/artifact/published\""));
        // A resume replays the transcript's published pages into that row.
        assert!(bridge.contains("restoreArtifacts(id, messages)"));
        assert!(bridge.contains("findSubagent(session, message.parent_tool_use_id)"));
        assert!(bridge.contains("keepBackgroundSubagent(session, block.tool_use_id"));
        assert!(bridge.contains("result?.status === \"async_launched\""));
        assert!(bridge.contains("message.origin?.kind !== \"task-notification\""));
        assert!(bridge.contains("finishNotifiedSubagents(session, notifications)"));
        assert!(bridge.contains("resumeBackgroundSubagent(session, block.tool_use_id"));
        assert!(bridge.contains("processSubagentSystemMessage(session, message)"));
        assert!(bridge.contains("message.subtype === \"background_tasks_changed\""));
        assert!(bridge.contains("message.subtype === \"task_notification\""));
        assert!(bridge.contains("message.ambient === true"));
        assert!(bridge.contains("session.ambientSubagentTasks"));
        assert!(bridge.contains("clearForegroundSubagents(session)"));
        assert!(bridge.contains("if (!session.turn) {"));
        assert!(bridge.contains("beginUntrackedTurn(session, message)"));
        assert!(bridge.contains("await consumeMessage(session, message)"));
        assert!(bridge.contains("session.automaticTurnsPending > 0"));
        assert!(bridge.contains("if (message.isReplay === true) return;"));
        assert!(
            bridge.contains("message.type !== \"stream_event\" && message.type !== \"assistant\"")
        );
        assert!(bridge.contains("notify(\"turn/subagents/updated\""));
    }

    /// 교차 제공자 검증자는 Agent 도구가 아니라 셸로 뜬다. 명령만 보이면 몇 개가
    /// 돌고 언제 끝나는지 알 수 없으므로 같은 서브에이전트 목록에 올린다.
    #[test]
    fn bridge_lists_shell_launched_delegated_agents_as_subagents() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("else if (name === \"Bash\") startDelegatedSubagent(session, block);"));
        assert!(bridge.contains("const DELEGATED_AGENT_PATTERN = /\\bcodex\\s+exec\\b/;"));
        // 표시 이름은 실제로 지정된 모델을 따른다.
        assert!(bridge.contains("name: firstLine(delegatedAgentModel(command) || \"codex\", 40)"));
        // 위임 실행이 아닌 일반 명령은 목록에 올리지 않는다.
        assert!(bridge.contains("if (!DELEGATED_AGENT_PATTERN.test(command)) return;"));
    }

    /// 백그라운드 목록은 하위 에이전트만의 것이 아니다. 백그라운드로 돌린 명령을
    /// 종류로 걸러 내면 실행 중인 일이 화면에서 통째로 사라진다.
    #[test]
    fn bridge_lists_background_commands_next_to_subagents() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");

        assert!(bridge.contains("name: known?.name || backgroundTaskName(task?.task_type)"));
        assert!(!bridge.contains("if (!running && !known && !isSubagentTaskType(task?.task_type))"));
        assert!(bridge.contains("function backgroundTaskName(taskType)"));
    }
}
