use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, fs,
    io::ErrorKind,
    path::{Path, PathBuf},
    process,
    sync::{Arc, Mutex as StdMutex},
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::task::JoinSet;

use crate::{
    app_server::{AppServer, AppServerClient, ServerEvent},
    claude::{
        ClaudeClient, ClaudeServer, is_claude_model, is_claude_request_id, is_claude_thread,
        raw_thread_id, visible_thread_id,
    },
    language::tr,
    open_code::{AcpAgent, OpenCodeServer, is_open_code_model},
    state::ModelProvider,
};

const CLAUDE_PREFERRED_PERMISSION_MODE: &str = "auto";

#[derive(Clone)]
pub enum IntegrationClient {
    Codex(AppServerClient),
    Claude(ClaudeClient),
}

impl IntegrationClient {
    pub async fn request(&self, method: &str, params: Value) -> Result<Value> {
        match self {
            Self::Codex(client) => client.request(method, params).await,
            Self::Claude(client) => client.request(method, params).await,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
enum RuntimeKind {
    Codex,
    OpenCode,
    Claude,
    /// 공유 기록 파일에는 남기지 않는다. [`stored_route`] 참고.
    Antigravity,
}

impl RuntimeKind {
    fn label(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
            Self::Claude => "Claude",
            Self::Antigravity => "Antigravity",
        }
    }

    /// ACP로 움직이는 두 런타임은 요청 경로가 같다.
    fn is_acp(self) -> bool {
        matches!(self, Self::OpenCode | Self::Antigravity)
    }
}

impl From<AcpAgent> for RuntimeKind {
    fn from(agent: AcpAgent) -> Self {
        match agent {
            AcpAgent::OpenCode => Self::OpenCode,
            AcpAgent::Antigravity => Self::Antigravity,
        }
    }
}

/// 공유 기록 없이도 `-r`이 Antigravity 대화를 알아보게 하는 접두사.
const ANTIGRAVITY_THREAD: &str = "agy_";

#[derive(Clone, Serialize, Deserialize)]
struct Route {
    active: RuntimeKind,
    codex_id: Option<String>,
    open_code_id: Option<String>,
    claude_id: Option<String>,
    cwd: PathBuf,
    codex_seen_through: u64,
    open_code_seen_through: u64,
    claude_seen_through: u64,
    /// The model and effort this thread's Claude turns last ran on. The SDK
    /// transcript records neither — it names the resolved model, not the id the
    /// picker uses, and never the effort — so a resumed session would otherwise
    /// reopen on the launch defaults no matter what it was running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_effort: Option<String>,
    /// OpenCode's ACP session/load response reports the workspace defaults, not
    /// the selection the loaded session last ran on. Keep that selection beside
    /// the route so resume can restore both the runtime and the picker.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_code_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    open_code_effort: Option<String>,
    #[serde(skip)]
    antigravity_id: Option<String>,
    #[serde(skip)]
    antigravity_seen_through: u64,
    /// Monotonic-enough wall-clock stamp used when several dvz processes merge
    /// their route maps. Older route files deserialize this as zero.
    #[serde(default)]
    updated_at: u64,
}

impl Route {
    fn backing_count(&self) -> usize {
        [
            self.codex_id.is_some(),
            self.open_code_id.is_some(),
            self.claude_id.is_some(),
        ]
        .into_iter()
        .filter(|present| *present)
        .count()
    }

    /// Worth keeping across launches when the thread's own id may not name the session
    /// that resumes it: a thread that mixed runtimes, or a Claude-backed one, whose id
    /// the CLI can rotate while the thread keeps the id it was announced under.
    fn is_worth_storing(&self) -> bool {
        self.backing_count() > 1 || self.claude_id.is_some() || self.open_code_model.is_some()
    }

    fn has_claude_codex_backings(&self) -> bool {
        self.claude_id.is_some() && self.codex_id.is_some()
    }

    fn touch(&mut self) {
        self.updated_at = store_timestamp();
    }

    fn seen_through(&self, kind: RuntimeKind) -> u64 {
        match kind {
            RuntimeKind::Codex => self.codex_seen_through,
            RuntimeKind::OpenCode => self.open_code_seen_through,
            RuntimeKind::Claude => self.claude_seen_through,
            RuntimeKind::Antigravity => self.antigravity_seen_through,
        }
    }

    fn note_seen_through(&mut self, kind: RuntimeKind, block_id: u64) {
        let seen = match kind {
            RuntimeKind::Codex => &mut self.codex_seen_through,
            RuntimeKind::OpenCode => &mut self.open_code_seen_through,
            RuntimeKind::Claude => &mut self.claude_seen_through,
            RuntimeKind::Antigravity => &mut self.antigravity_seen_through,
        };
        *seen = (*seen).max(block_id);
    }

    fn acp_id(&self, kind: RuntimeKind) -> Option<&String> {
        match kind {
            RuntimeKind::OpenCode => self.open_code_id.as_ref(),
            RuntimeKind::Antigravity => self.antigravity_id.as_ref(),
            RuntimeKind::Codex | RuntimeKind::Claude => None,
        }
    }
}

pub(crate) struct SessionPage {
    primary: Value,
    open_code: Option<Value>,
    antigravity: Option<Value>,
    claude: Option<Value>,
    limit: usize,
}

pub struct BackendServer {
    codex: Option<AppServer>,
    picker_codex: JoinSet<Result<AppServer>>,
    picker_claude: JoinSet<Result<Value>>,
    codex_unavailable_reason: Option<String>,
    open_code: Option<OpenCodeServer>,
    antigravity: Option<OpenCodeServer>,
    claude: ClaudeServer,
    codex_path: PathBuf,
    open_code_path: PathBuf,
    routes: Arc<StdMutex<HashMap<String, Route>>>,
    aliases: Arc<StdMutex<HashMap<String, String>>>,
    /// visible thread → the id that names the session a later `-r` has to resume.
    /// It equals the visible id until a thread outlives the runtime it was named
    /// after (a Claude-named room whose turns now run on Codex, a Claude session the
    /// CLI persisted under a rotated uuid).
    resume_ids: Arc<StdMutex<HashMap<String, String>>>,
    /// Rebind notices raised while answering a request, drained by `next_event`.
    pending_events: Arc<StdMutex<VecDeque<ServerEvent>>>,
    route_store_path: Option<PathBuf>,
    writes: Arc<SessionWrites>,
    cwd: PathBuf,
}

enum SessionWrite {
    Routes(Arc<StdMutex<HashMap<String, Route>>>),
    History(ProviderHandoff),
}

impl SessionWrite {
    fn save(&self, path: &Path) -> Result<()> {
        match self {
            Self::Routes(routes) => {
                let snapshot = routes.lock().expect("routes mutex").clone();
                save_routes(path, &snapshot)
            }
            Self::History(history) => save_provider_handoff(path, history),
        }
    }
}

// 같은 파일에는 한 번에 한 작업만 쓴다. 잠금을 기다리는 동안 쌓인 중간 사본은
// 건너뛰되 아직 기록하지 않은 최신 대화도 즉시 재개할 수 있어야 한다.
#[derive(Default)]
struct SessionWrites {
    pending: StdMutex<HashMap<PathBuf, Arc<SessionWrite>>>,
    drained: tokio::sync::Notify,
}

impl SessionWrites {
    fn enqueue(self: &Arc<Self>, path: PathBuf, write: SessionWrite, events: Arc<StdMutex<VecDeque<ServerEvent>>>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            let _ = write.save(&path);
            return;
        };
        if self.pending.lock().unwrap().insert(path.clone(), Arc::new(write)).is_some() {
            return;
        }
        let queue = self.clone();
        runtime.spawn_blocking(move || loop {
            let current = queue.pending.lock().unwrap()[&path].clone();
            let result = current.save(&path);
            let mut pending = queue.pending.lock().unwrap();
            if Arc::ptr_eq(&pending[&path], &current) {
                pending.remove(&path);
                if let Err(error) = result {
                    events.lock().unwrap().push_back(ServerEvent::ProtocolWarning(tr(
                        format!("세션 기록 저장 실패: {error}"), format!("Failed to save session history: {error}"),
                    )));
                }
                if pending.is_empty() { queue.drained.notify_one(); }
                break;
            }
        });
    }

    async fn flush(&self) {
        while !self.pending.lock().unwrap().is_empty() {
            self.drained.notified().await;
        }
    }
}

impl BackendServer {
    pub async fn spawn(
        codex_path: &Path,
        open_code_path: &Path,
        node_path: &Path,
        claude_path: &Path,
        cwd: &Path,
    ) -> Result<Self> {
        let claude = ClaudeServer::new(node_path, claude_path, cwd)?;
        let route_store_path = route_store_path();
        let routes = route_store_path
            .as_deref()
            .map(load_routes)
            .unwrap_or_default();
        let aliases = route_aliases(&routes);
        let resume_ids = route_resume_ids(&routes);
        Ok(Self {
            codex: None,
            picker_codex: JoinSet::new(),
            picker_claude: JoinSet::new(),
            codex_unavailable_reason: None,
            open_code: None,
            antigravity: None,
            claude,
            codex_path: codex_path.to_path_buf(),
            open_code_path: open_code_path.to_path_buf(),
            routes: Arc::new(StdMutex::new(routes)),
            aliases: Arc::new(StdMutex::new(aliases)),
            resume_ids: Arc::new(StdMutex::new(resume_ids)),
            pending_events: Arc::new(StdMutex::new(VecDeque::new())),
            route_store_path,
            writes: Arc::default(),
            cwd: cwd.to_path_buf(),
        })
    }

    pub async fn initialize(&mut self) -> Result<()> {
        if let Some(codex) = self.codex.as_ref()
            && let Err(error) = codex.initialize().await
        {
            self.codex_unavailable_reason = Some(error.to_string());
            if let Some(codex) = self.codex.take() {
                codex.shutdown().await;
            }
        }
        if let Some(open_code) = self.open_code.take() {
            if let Err(error) = open_code.initialize().await {
                open_code.shutdown().await;
                return Err(error);
            }
            self.open_code = Some(open_code);
        }
        Ok(())
    }

    pub fn has_codex(&self) -> bool {
        self.codex.is_some()
    }

    pub fn codex_unavailable_reason(&self) -> Option<&str> {
        self.codex_unavailable_reason.as_deref()
    }

    // 선택하기 전에는 연결 초기화와 모델 조회까지만 허용한다. 준비한 서버의
    // 이벤트가 현재 대화로 흘러들지 않도록 실제 선택 전까지 별도로 보관한다.
    pub(crate) fn prepare_picker(&mut self, target: Option<ModelProvider>) {
        if target == Some(ModelProvider::Codex) && self.codex.is_none() {
            if self.picker_codex.is_empty() {
                let path = self.codex_path.clone();
                self.picker_codex.spawn(async move {
                    anyhow::ensure!(crate::state::codex_provider_enabled());
                    launch_codex(&path).await
                });
            }
        } else if !self.picker_codex.is_empty() {
            let unused = std::mem::take(&mut self.picker_codex);
            tokio::spawn(discard_picker_codex(unused));
        }
        if target == Some(ModelProvider::Claude) {
            if self.picker_claude.is_empty() {
                let client = self.claude.client();
                let cwd = self.cwd.clone();
                self.picker_claude.spawn(async move {
                    anyhow::ensure!(crate::state::claude_provider_enabled());
                    client.request("model/list", json!({ "cwd": cwd })).await
                });
            }
        } else if !self.picker_claude.is_empty() {
            self.picker_claude = JoinSet::new();
        }
    }

    pub async fn activate_claude_catalog(&mut self) -> Value {
        if let Some(Ok(Ok(catalog))) = self.picker_claude.join_next().await
            && catalog["data"].as_array().is_some_and(|data| !data.is_empty())
        {
            return catalog;
        }
        self.claude_model_catalog().await
    }

    pub async fn start_codex(&mut self) -> Result<()> {
        if self.codex.is_some() {
            return Ok(());
        }
        // A PC that cannot reach the app-server turns the connection off in
        // `/provider`; every path into Codex — launch, resume, switch — stops
        // here rather than waiting out a spawn that will never answer.
        if !crate::state::codex_provider_enabled() {
            let reason = tr(
                "Codex provider 연결이 꺼져 있습니다. /provider에서 Codex를 켜세요.",
                "The Codex provider connection is off. Turn Codex on in /provider.",
            )
            .to_owned();
            self.codex_unavailable_reason = Some(reason.clone());
            anyhow::bail!(reason);
        }
        // 사전 준비에 실패했거나 메뉴가 열린 사이 종료된 서버는 실제 선택 때 새로 시작한다.
        let codex = match self.picker_codex.join_next().await {
            Some(Ok(Ok(server))) if !server.is_closed() => server,
            _ => launch_codex(&self.codex_path).await.inspect_err(|error| {
                self.codex_unavailable_reason = Some(error.to_string());
            })?,
        };
        self.codex_unavailable_reason = None;
        if let Some(computer) = self.claude.computer_mcp() {
            codex.client().serve_computer(&computer);
        }
        self.codex = Some(codex);
        Ok(())
    }

    pub async fn request(&self, method: &str, mut params: Value) -> Result<Value> {
        match method {
            "model/list" => combined_model_catalog(
                async {
                    match &self.codex {
                        Some(codex) => codex.request(method, params).await,
                        None => Ok(empty_list_response()),
                    }
                },
                async {
                    let mut models = Vec::new();
                    for server in [&self.open_code, &self.antigravity].into_iter().flatten() {
                        if let Ok(mut catalog) = server.model_catalog(&self.cwd).await
                            && let Some(found) = catalog["data"].as_array_mut()
                        {
                            models.append(found);
                        }
                    }
                    Some(json!({ "data": models }))
                },
                self.claude_model_catalog(),
            ).await,
            "thread/list" => Ok(self.finish_session_list(self.fetch_session_list(params).await?)),
            "thread/start" => {
                let model = params.get("model").and_then(Value::as_str);
                if model.is_some_and(is_claude_model) {
                    let cwd = request_cwd(&params).unwrap_or_else(|| self.cwd.clone());
                    let mut response = self
                        .claude
                        .request("session/start", claude_session_params(&params, &cwd, None))
                        .await?;
                    self.register_claude_response(&mut response, cwd)?;
                    Ok(response)
                } else if let Some(kind) = model.and_then(AcpAgent::of_model).map(RuntimeKind::from) {
                    let cwd = request_cwd(&params).unwrap_or_else(|| self.cwd.clone());
                    let response = self
                        .acp(kind)?
                        .start_session(
                            &cwd,
                            model.expect("checked"),
                            params.get("effort").and_then(Value::as_str),
                        )
                        .await?;
                    let (id, response) = self.register_acp_response(kind, response, cwd)?;
                    self.note_selection(&id, model, params.get("effort").and_then(Value::as_str), None);
                    Ok(response)
                } else {
                    let response = self.codex()?.request(method, params).await?;
                    self.register_codex_response(&response);
                    Ok(response)
                }
            }
            "thread/resume" => {
                let visible = self.canonical_visible(thread_id(&params)?);
                if self.route_kind(&visible) == RuntimeKind::Claude {
                    let backing = self
                        .backing_id(&visible, RuntimeKind::Claude)
                        .unwrap_or_else(|_| raw_thread_id(&visible).to_owned());
                    let route = self.route(&visible);
                    let cwd = request_cwd(&params)
                        .or_else(|| route.as_ref().map(|route| route.cwd.clone()))
                        .unwrap_or_else(|| self.cwd.clone());
                    apply_remembered_claude_selection(&mut params, route.as_ref());
                    let mut response = self
                        .claude
                        .request(
                            "session/resume",
                            claude_session_params(&params, &cwd, Some(&backing)),
                        )
                        .await?;
                    self.register_claude_response_as(&mut response, cwd, Some(&visible))?;
                    Ok(response)
                } else if let Some(kind) = Some(self.route_kind(&visible)).filter(|kind| kind.is_acp()) {
                    let open_code = self.acp(kind)?;
                    let route = self.route(&visible);
                    let cwd = request_cwd(&params)
                        .or_else(|| route.as_ref().map(|route| route.cwd.clone()))
                        .unwrap_or_else(|| self.cwd.clone());
                    apply_remembered_open_code_selection(&mut params, route.as_ref());
                    let backing = self.backing_id(&visible, kind)?;
                    let mut response = open_code.resume_session(&cwd, &backing).await?;
                    let model = params
                        .get("model")
                        .and_then(Value::as_str)
                        .filter(|model| AcpAgent::of_model(model).map(RuntimeKind::from) == Some(kind))
                        .map(ToOwned::to_owned);
                    let effort = params
                        .get("effort")
                        .and_then(Value::as_str)
                        .filter(|effort| !effort.is_empty())
                        .map(ToOwned::to_owned);
                    if let Some(model) = model.as_deref() {
                        open_code
                            .set_model(&backing, model, effort.as_deref())
                            .await?;
                        response["model"] = json!(model);
                        if let Some(effort) = effort.as_deref() {
                            response["reasoningEffort"] = json!(effort);
                        }
                    }
                    response["id"] = json!(visible);
                    response["thread"]["id"] = json!(visible);
                    self.register_acp_route(&visible, kind, backing, cwd);
                    Ok(response)
                } else {
                    let backing = self.backing_id(&visible, RuntimeKind::Codex)?;
                    params["threadId"] = json!(backing);
                    let response = self.codex()?.request(method, params).await?;
                    Ok(self.register_codex_response_as(response, &visible))
                }
            }
            "thread/turns/list"
                if self.is_mixed_provider_route(&self.canonical_visible(thread_id(&params)?)) =>
            {
                let visible = self.canonical_visible(thread_id(&params)?);
                if let Some(page) = self.saved_history(&visible) {
                    return Ok(page);
                }
                self.mixed_provider_history(&visible, &params).await
            }
            "thread/turns/list"
                if self.route_kind(thread_id(&params)?).is_acp() =>
            {
                let visible = self.canonical_visible(thread_id(&params)?);
                let kind = self.route_kind(&visible);
                if let Some(page) = self.saved_history(&visible) {
                    return Ok(page);
                }
                // 사이드카가 없으면 session/load가 재생해 준 내역으로 채운다.
                // opencode CLI에서 만든 세션도 이 경로로 복원된다.
                let backing = self
                    .backing_id(&visible, kind)
                    .unwrap_or_else(|_| visible.clone());
                let page = match self.acp(kind) {
                    Ok(open_code) => open_code.history_page(&backing).await,
                    Err(_) => None,
                };
                Ok(page.unwrap_or_else(|| json!({ "data": [], "nextCursor": null })))
            }
            "thread/turns/list" if self.route_kind(thread_id(&params)?) == RuntimeKind::Claude => {
                let visible = self.canonical_visible(thread_id(&params)?);
                let route = self.route(&visible);
                let backing = self.backing_id(&visible, RuntimeKind::Claude)?;
                self.claude
                    .request(
                        "session/history",
                        json!({
                            "sessionId": backing,
                            "cwd": route.map(|route| route.cwd).unwrap_or_else(|| self.cwd.clone())
                        }),
                    )
                    .await
            }
            "thread/turns/list" => {
                let visible = self.canonical_visible(thread_id(&params)?);
                params["threadId"] = json!(self.backing_id(&visible, RuntimeKind::Codex)?);
                self.codex()?.request(method, params).await
            }
            "turn/start" | "turn/steer" => {
                let visible = self.canonical_visible(thread_id(&params)?);
                let previous = self.route_kind(&visible);
                let selected =
                    selected_runtime(params.get("model").and_then(Value::as_str), previous);
                let snapshot = take_provider_handoff(&mut params);
                let switching = method == "turn/start" && selected != previous;
                let seen_through = self
                    .route(&visible)
                    .map(|route| route.seen_through(selected))
                    .unwrap_or_default();
                let handoff_context = switching
                    .then(|| {
                        snapshot.as_ref().and_then(|snapshot| {
                            snapshot.context_since(seen_through, previous, selected)
                        })
                    })
                    .flatten();
                if let Some(context) = handoff_context.as_deref() {
                    insert_handoff_context(&mut params, context);
                }
                let turn_context = combined_turn_instructions(&params, selected);

                // Read before the request: the Codex branch consumes `params`.
                let turn_model = params
                    .get("model")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let turn_effort = params
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
                let response: Result<Value> = async {
                    if selected == RuntimeKind::Claude {
                        let backing = self.ensure_claude_route(&visible, &params).await?;
                        // Steering joins the turn already running, so it carries no
                        // model or permission change of its own.
                        if method == "turn/steer" {
                            return self
                                .claude_turn(
                                    &visible,
                                    &backing,
                                    "session/steer",
                                    json!({
                                        "sessionId": backing,
                                        "input": params.get("input").cloned().unwrap_or_else(|| json!([])),
                                        "expectedTurnId": params
                                            .get("expectedTurnId")
                                            .cloned()
                                            .unwrap_or(Value::Null),
                                        "handoffContext": turn_context,
                                        // 이 입력이 역할을 바꿨거나 합류할 턴이 사라져 새 턴이
                                        // 될 수 있어, 지금 역할의 제한을 늘 함께 보낸다.
                                        "toolPolicy": params.get("toolPolicy").cloned().unwrap_or(Value::Null)
                                    }),
                                    &params,
                                )
                                .await;
                        }
                        self.claude_turn(
                                &visible,
                                &backing,
                                "session/prompt",
                                json!({
                                    "sessionId": backing,
                                    "crashRestart": params.get("claudeCrashRestart") == Some(&Value::Bool(true)),
                                    "input": params.get("input").cloned().unwrap_or_else(|| json!([])),
                                    "model": params.get("model").cloned().unwrap_or(Value::Null),
                                    "effort": params.get("effort").cloned().unwrap_or(Value::Null),
                                    "ultracode": params.get("ultracode").and_then(Value::as_bool).unwrap_or(false),
                                    // Read per prompt so a `/advisor` change reaches the
                                    // live session; null leaves the session's as it is.
                                    "advisorModel": crate::state::claude_advisor(),
                                    "permissionMode": CLAUDE_PREFERRED_PERMISSION_MODE,
                                    "handoffContext": turn_context,
                                    "toolPolicy": params.get("toolPolicy").cloned().unwrap_or(Value::Null)
                                }),
                                &params,
                            )
                            .await
                    } else if selected.is_acp() {
                        let (backing, model) = self.ensure_acp_route(&visible, selected, &params).await?;
                        if let Some(model) = model {
                            self.acp(selected)?
                                .set_model(
                                    &backing,
                                    &model,
                                    params.get("effort").and_then(Value::as_str),
                                )
                                .await?;
                        }
                        let input = params
                            .get("input")
                            .and_then(Value::as_array)
                            .map(Vec::as_slice)
                            .unwrap_or_default();
                        let turn = self
                            .acp(selected)?
                            .start_prompt_content(
                                &backing,
                                input,
                                turn_context.as_deref(),
                                method == "turn/steer",
                            )
                            .await?;
                        Ok(json!({ "turn": { "id": turn } }))
                    } else {
                        let backing = self.ensure_codex_route(&visible, &params).await?;
                        prepare_codex_turn_context(&mut params);
                        if method == "turn/start" {
                            apply_codex_tool_policy(&mut params);
                            apply_codex_question_mode(&mut params)?;
                        } else if let Some(object) = params.as_object_mut() {
                            object.remove("toolPolicy");
                        }
                        params["threadId"] = json!(backing);
                        self.codex()?.request(method, params).await
                    }
                }
                .await;

                if response.is_ok() {
                    self.note_selection(&visible, turn_model.as_deref(), turn_effort.as_deref(),
                        snapshot.as_ref().map(|view| (previous, view.last_block_id)));
                } else if switching {
                    self.restore_active_route(&visible, previous);
                }
                response
            }
            "turn/interrupt" => {
                let visible = thread_id(&params)?;
                let kind = self.route_kind(visible);
                if kind == RuntimeKind::Claude {
                    let backing = self.backing_id(visible, RuntimeKind::Claude)?;
                    self.claude
                        .request("session/interrupt", json!({ "sessionId": backing }))
                        .await
                } else if kind.is_acp() {
                    let backing = self.backing_id(visible, kind)?;
                    self.acp(kind)?.cancel(&backing)?;
                    Ok(json!({}))
                } else {
                    params["threadId"] = json!(self.backing_id(visible, RuntimeKind::Codex)?);
                    self.codex()?.request(method, params).await
                }
            }
            // 작업 창이 보는 백그라운드 명령의 출력 끝부분과 x 중지. Claude만 SDK가 해 준다.
            "task/output" | "task/stop" => {
                let id = params.get("id").and_then(Value::as_str).map(str::to_owned);
                self.task_request(thread_id(&params)?, method, id).await
            }
            "thread/fork" => {
                let visible = thread_id(&params)?;
                let cwd = request_cwd(&params)
                    .or_else(|| self.route(visible).map(|route| route.cwd))
                    .unwrap_or_else(|| self.cwd.clone());
                if self.route_kind(visible) == RuntimeKind::Claude {
                    let backing = self.backing_id(visible, RuntimeKind::Claude)?;
                    let mut response = self
                        .claude
                        .request("session/fork", {
                            let mut request = claude_session_params(&params, &cwd, None);
                            request["sessionId"] = json!(backing);
                            request
                        })
                        .await?;
                    self.register_claude_response(&mut response, cwd)?;
                    // The fork's own route has no turns yet, so remember what it
                    // opened on; a later resume would otherwise fall back to the
                    // bridge defaults instead of the parent's selection.
                    if let Some(forked) = response
                        .get("id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                    {
                        let model = response
                            .get("model")
                            .and_then(Value::as_str)
                            .or_else(|| params.get("model").and_then(Value::as_str))
                            .map(ToOwned::to_owned);
                        let effort = response
                            .get("reasoningEffort")
                            .and_then(Value::as_str)
                            .filter(|effort| !effort.is_empty())
                            .or_else(|| params.get("effort").and_then(Value::as_str))
                            .map(ToOwned::to_owned);
                        self.note_selection(&forked, model.as_deref(), effort.as_deref(), None);
                    }
                    Ok(response)
                } else if let Some(kind) = Some(self.route_kind(visible)).filter(|kind| kind.is_acp()) {
                    let backing = self.backing_id(visible, kind)?;
                    let model = params.get("model").and_then(Value::as_str);
                    let effort = params
                        .get("effort")
                        .and_then(Value::as_str)
                        .filter(|effort| !effort.is_empty());
                    let response = self
                        .acp(kind)?
                        .fork_session(&cwd, &backing, model, effort)
                        .await?;
                    let (id, response) = self.register_acp_response(kind, response, cwd)?;
                    self.note_selection(
                        &id,
                        response.get("model").and_then(Value::as_str),
                        response.get("reasoningEffort").and_then(Value::as_str),
                        None,
                    );
                    Ok(response)
                } else {
                    params["threadId"] = json!(self.backing_id(visible, RuntimeKind::Codex)?);
                    let response = self.codex()?.request(method, params).await?;
                    self.register_codex_response(&response);
                    Ok(response)
                }
            }
            "thread/compact/start" => {
                let visible = thread_id(&params)?;
                if self.route_kind(visible) == RuntimeKind::Claude {
                    let backing = self.backing_id(visible, RuntimeKind::Claude)?;
                    self.claude
                        .request("session/compact", json!({ "sessionId": backing }))
                        .await
                } else if let Some(kind) = Some(self.route_kind(visible)).filter(|kind| kind.is_acp()) {
                    let backing = self.backing_id(visible, kind)?;
                    let turn = self.acp(kind)?.start_prompt(&backing, "/compact").await?;
                    Ok(json!({ "turn": { "id": turn } }))
                } else {
                    params["threadId"] = json!(self.backing_id(visible, RuntimeKind::Codex)?);
                    self.codex()?.request(method, params).await
                }
            }
            // Each runtime keeps the name in its own session store, where its
            // session list — and DevezCode — read it. A conversation that switched
            // providers lists whichever half ran last, so every half is named.
            "thread/name/set" => {
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .filter(|name| !name.trim().is_empty())
                    .context(tr("세션 이름을 입력하세요.", "Enter a session name."))?;
                let visible = self.canonical_visible(thread_id(&params)?);
                let active = self.route_kind(&visible);
                anyhow::ensure!(active != RuntimeKind::Antigravity, tr(
                    "Antigravity 대화는 이름을 바꿀 수 없습니다.",
                    "Antigravity conversations can't be renamed.",
                ));
                let cwd = self
                    .route(&visible)
                    .map(|route| route.cwd)
                    .unwrap_or_else(|| self.cwd.clone());
                let mut renamed = Ok(json!({}));
                for kind in [
                    RuntimeKind::Claude,
                    RuntimeKind::Codex,
                    RuntimeKind::OpenCode,
                ] {
                    let Ok(backing) = self.backing_id(&visible, kind) else {
                        continue;
                    };
                    let result = if kind == RuntimeKind::Claude {
                        self.claude
                            .request(
                                "session/rename",
                                json!({ "sessionId": backing, "name": params["name"], "cwd": cwd }),
                            )
                            .await
                    } else if kind == RuntimeKind::OpenCode {
                        match self.open_code() {
                            Ok(open_code) => {
                                open_code
                                    .provider_api()
                                    .rename_session(&backing, name)
                                    .await
                            }
                            Err(error) => Err(error),
                        }
                    } else {
                        match self.codex() {
                            Ok(codex) => {
                                codex
                                    .request(method, json!({ "threadId": backing, "name": params["name"] }))
                                    .await
                            }
                            Err(error) => Err(error),
                        }
                    };
                    if kind == active {
                        renamed = result;
                    }
                }
                renamed
            }
            "claude/permissions/status" => self.claude.request("permissions/status", params).await,
            "claude/account/read" => self.claude.request("account/read", params).await,
            // Claude's `/login` runs on the Claude bridge, whose login ids carry `claude:`.
            "account/login/start" if params["type"] == "claudeai" => {
                self.claude.request(method, params).await
            }
            "account/login/cancel"
                if params["loginId"].as_str().is_some_and(|id| id.starts_with("claude:")) =>
            {
                self.claude.request(method, params).await
            }
            "claude/permissions/update" => self.claude.request("permissions/update", params).await,
            "claude/permissions/auto-mode" => {
                self.claude.request("permissions/auto-mode", params).await
            }
            "claude/permissions/retry" => {
                let visible = thread_id(&params)?;
                if self.route_kind(visible) != RuntimeKind::Claude {
                    return Err(anyhow::anyhow!(tr(
                        "Claude 세션에서만 권한 거부를 재시도할 수 있습니다.",
                        "Permission denials can be retried only in a Claude session.",
                    )));
                }
                params["sessionId"] = json!(self.backing_id(visible, RuntimeKind::Claude)?);
                self.claude.request("permissions/retry", params).await
            }
            // Only Claude has permission modes. A thread on another runtime — or
            // one Claude has not started yet — keeps the mode the next turn carries.
            "thread/permissionMode/set" => {
                let visible = thread_id(&params)?;
                if self.route_kind(visible) != RuntimeKind::Claude {
                    return Ok(json!({}));
                }
                let Ok(backing) = self.backing_id(visible, RuntimeKind::Claude) else {
                    return Ok(json!({}));
                };
                self.claude
                    .request(
                        "session/permissionMode",
                        json!({
                            "sessionId": backing,
                            "permissionMode": CLAUDE_PREFERRED_PERMISSION_MODE
                        }),
                    )
                    .await
            }
            "thread/unsubscribe" if self.route_kind(thread_id(&params)?) == RuntimeKind::Claude => {
                let visible = thread_id(&params)?;
                let backing = self.backing_id(visible, RuntimeKind::Claude)?;
                self.claude
                    .request(
                        "session/close",
                        json!({ "sessionId": backing, "delete": true }),
                    )
                    .await
            }
            "thread/settings/update" | "thread/unsubscribe"
                if matches!(
                    self.route_kind(thread_id(&params)?),
                    RuntimeKind::OpenCode | RuntimeKind::Antigravity | RuntimeKind::Claude
                ) =>
            {
                Ok(json!({}))
            }
            "config/value/write" if vibe_setting_write(&params)? => Ok(json!({})),
            "config/value/write" if provider_default_write(&params)? => Ok(json!({})),
            _ => self.codex()?.request(method, self.codex_thread_params(params)?).await,
        }
    }

    pub fn fetch_session_list(&self, mut params: Value) -> impl Future<Output = Result<SessionPage>> + Send + use<> {
        let provider = params.as_object_mut().and_then(|object| object.remove("provider"));
        let include = |name: &str| provider.as_ref().and_then(Value::as_str).is_none_or(|id| id == name);
        let codex = self.client().filter(|_| include("codex"));
        let claude = include("claude").then(|| self.claude.client());
        let cwd = request_cwd(&params);
        let open_code = self.open_code.as_ref().filter(|_| include("opencode"))
            .map(|server| server.list_sessions(cwd.as_deref()));
        let antigravity = self.antigravity.as_ref().filter(|_| include("antigravity"))
            .map(|server| server.list_sessions(cwd.as_deref()));
        let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(100) as usize;
        async move {
            let (primary, open_code, antigravity, claude) = tokio::join!(
                async {
                    match codex {
                        Some(client) => client.request("thread/list", params).await,
                        None => Ok(empty_list_response()),
                    }
                },
                async {
                    match open_code {
                        Some(request) => Some(request.await),
                        None => None,
                    }
                },
                async {
                    match antigravity {
                        Some(request) => Some(request.await),
                        None => None,
                    }
                },
                async {
                    match claude {
                        Some(client) => Some(client.request("session/list", json!({"cwd": cwd, "limit": limit})).await),
                        None => None,
                    }
                }
            );
            // 전체 목록에서는 한 제공자의 실패가 다른 쪽 목록까지 가리지 않게 한다.
            let optional = |result: Option<Result<Value>>| match result {
                Some(Err(error)) if provider.is_some() => Err(error),
                Some(Ok(value)) => Ok(Some(value)),
                _ => Ok(None),
            };
            Ok(SessionPage { primary: primary?, open_code: optional(open_code)?, antigravity: optional(antigravity)?, claude: optional(claude)?, limit })
        }
    }

    pub fn finish_session_list(&self, page: SessionPage) -> Value {
        let SessionPage { mut primary, open_code, antigravity, claude, limit } = page;
        if !primary.is_object() { primary = empty_list_response(); }
        let take_rows = |value: &mut Value| value.get_mut("data").map(Value::take).unwrap_or_default();
        let mut sessions = Vec::new();
        let mut discovered = false;
        for (kind, mut data) in [
            (RuntimeKind::Codex, take_rows(&mut primary)),
            (RuntimeKind::OpenCode, open_code.map(|mut value| take_rows(&mut value)).unwrap_or_default()),
            (RuntimeKind::Antigravity, antigravity.map(|mut value| take_rows(&mut value)).unwrap_or_default()),
            (RuntimeKind::Claude, claude.map(|mut value| take_rows(&mut value)).unwrap_or_default()),
        ] {
            let Some(items) = data.as_array_mut() else { continue };
            for mut session in items.drain(..) {
                if let Some(id) = session["id"].as_str() {
                    let backing = if kind == RuntimeKind::Claude { raw_thread_id(id) } else { id };
                    let fallback = if kind == RuntimeKind::Antigravity {
                        format!("{ANTIGRAVITY_THREAD}{id}")
                    } else {
                        id.to_owned()
                    };
                    let visible = self.visible_id(backing, &fallback);
                    discovered |= self.register_discovered_route(
                        &visible, kind, backing, session_cwd(&session, &self.cwd),
                    );
                    session["id"] = json!(visible);
                }
                merge_session(&mut sessions, session);
            }
        }
        if discovered {
            self.refresh_aliases();
            self.persist_routes();
        }
        sessions.sort_by_key(|session| std::cmp::Reverse(session_updated_at(session)));
        sessions.truncate(limit);
        primary["data"] = Value::Array(sessions);
        primary
    }

    pub async fn claude_model_catalog(&self) -> Value {
        match self.claude.request("model/list", json!({ "cwd": self.cwd })).await {
            Ok(catalog) if catalog["data"].as_array().is_some_and(|data| !data.is_empty()) => catalog,
            _ => crate::claude::model_catalog(),
        }
    }

    /// Antigravity를 띄우고 로그인된 계정의 모델을 읽는다.
    pub async fn start_antigravity(&mut self) -> Result<Value> {
        let cwd = self.cwd.clone();
        self.ensure_antigravity().await?.model_catalog(&cwd).await.map_err(|error| {
            // ACP의 인증 필요 오류 코드.
            if error.to_string().contains("-32000") {
                error.context(tr(
                    "Antigravity에 로그인되어 있지 않습니다. 터미널에서 `agy login`을 실행한 뒤 다시 선택하세요.",
                    "Antigravity isn't signed in. Run `agy login` in a terminal, then choose it again.",
                ))
            } else {
                error
            }
        })
    }

    pub async fn open_code_model_catalog(&self, requested: Option<&str>) -> Result<Value> {
        self.open_code()?.model_catalog_for(&self.cwd, requested).await
    }

    /// Reads only Codex's model catalogue. The ordinary `model/list` route also
    /// merges Claude and OpenCode entries, which is useful at startup but would
    /// needlessly refresh other providers when `/new` only needs Codex changes.
    pub async fn codex_model_catalog(&self) -> Result<Value> {
        self.codex()?
            .request(
                "model/list",
                json!({ "includeHidden": false, "limit": 100 }),
            )
            .await
    }

    pub fn client(&self) -> Option<AppServerClient> {
        self.codex.as_ref().map(AppServer::client)
    }

    // 조회를 시작할 때의 실제 연결을 잡아 둔다. 기다리는 동안 입력이나 다른 세션이 진행될 수 있다.
    pub fn turn_status(&self, visible: &str, turn: String) -> impl Future<Output = Result<Value>> + Send + use<> {
        let kind = self.route_kind(visible);
        let backing = self.backing_id(visible, kind);
        let claude = self.claude.client();
        let codex = self.client();
        let open = self.acp(kind).ok().map(OpenCodeServer::client);
        async move {
            let id = backing?;
            match kind {
                RuntimeKind::Claude => claude.request("session/turnStatus", json!({"sessionId":id})).await,
                RuntimeKind::OpenCode | RuntimeKind::Antigravity => {
                    Ok(open.context("ACP unavailable")?.turn_status(&id, Some(&turn)).await)
                }
                RuntimeKind::Codex => {
                    let client = codex.context("Codex unavailable")?;
                    let mut response = client.request("thread/read", json!({"threadId": id})).await?;
                    // idle만으로는 직전 턴과 이번 턴을 구별하지 못한다.
                    if response.pointer("/thread/status/type").and_then(Value::as_str) == Some("idle") {
                        let page = client.request("thread/turns/list", json!({"threadId": id, "limit": 5})).await?;
                        response["thread"]["turns"] = page["data"].clone();
                    }
                    Ok(codex_turn_status(&response, Some(&turn)))
                }
            }
        }
    }

    pub fn task_request(&self, visible: &str, method: &str, id: Option<String>)
        -> impl Future<Output = Result<Value>> + Send + use<>
    {
        let claude = self.claude.client();
        let backing = (self.route_kind(visible) == RuntimeKind::Claude)
            .then(|| self.backing_id(visible, RuntimeKind::Claude));
        let rpc = match method {
            "task/stop" => "session/stopTask",
            "subagent/watch" => "session/watchSubagent",
            _ => "session/taskOutput",
        };
        async move {
            let Some(backing) = backing else {
                if rpc == "session/stopTask" {
                    anyhow::bail!(tr(
                        "Claude 세션에서만 백그라운드 명령을 멈출 수 있습니다.",
                        "Background commands can be stopped only in a Claude session.",
                    ));
                }
                return Ok(json!({}));
            };
            let mut params = json!({"sessionId":backing?, "id":id});
            if rpc == "session/watchSubagent" {
                params["incremental"] = json!(true);
            }
            claude.request(rpc, params).await
        }
    }

    pub fn needs_thread(&self, visible: &str, model: &str) -> bool {
        visible.is_empty() || self.backing_id(visible, selected_runtime(Some(model), self.route_kind(visible))).is_err()
    }

    pub fn prepare_thread(&self, visible: &str, params: Value) {
        let Some(model) = params["model"].as_str() else { return };
        let cwd = self.route(visible).map(|route| route.cwd)
            .or_else(|| request_cwd(&params)).unwrap_or_else(|| self.cwd.clone());
        if is_claude_model(model) {
            let client = self.claude.client();
            let request = claude_session_params(&params, &cwd, None);
            tokio::spawn(async move {
                let _ = client.request("session/prepare", request).await;
            });
        } else if AcpAgent::of_model(model).is_none() && let Some(codex) = &self.codex {
            codex.prepare_thread(if visible.is_empty() {
                params
            } else {
                switched_codex_params(&cwd, Some(model))
            });
        }
    }

    pub fn discard_prepared_thread(&self, model: &str) {
        if is_claude_model(model) {
            let client = self.claude.client();
            tokio::spawn(async move {
                let _ = client.request("session/discardPreparation", json!({})).await;
            });
        } else if let Some(codex) = &self.codex {
            codex.discard_prepared();
        }
    }

    /// Names a new thread from its first prompt: Codex with `codex_model`, Claude
    /// with Haiku, whose short title then outranks Claude Code's own. OpenCode
    /// names its sessions itself.
    pub fn title_new_thread(&self, thread_id: &str, codex_model: &str, prompt: &str) {
        match self.route_kind(thread_id) {
            RuntimeKind::Codex => {
                if let (Some(client), Ok(backing)) =
                    (self.client(), self.backing_id(thread_id, RuntimeKind::Codex))
                {
                    crate::app_server::spawn_thread_title(
                        &self.codex_path,
                        client,
                        backing,
                        codex_model,
                        prompt,
                    );
                }
            }
            RuntimeKind::Claude => {
                let Ok(backing) = self.backing_id(thread_id, RuntimeKind::Claude) else {
                    return;
                };
                let cwd = self
                    .route(&self.canonical_visible(thread_id))
                    .map(|route| route.cwd)
                    .unwrap_or_else(|| self.cwd.clone());
                let client = self.claude.client();
                let request = crate::app_server::title_request(prompt);
                tokio::spawn(async move {
                    let Some(title) = client
                        .request("session/title", json!({ "prompt": request }))
                        .await
                        .ok()
                        .and_then(|reply| {
                            reply
                                .get("reply")
                                .and_then(Value::as_str)
                                .and_then(crate::app_server::clean_title)
                        })
                    else {
                        return;
                    };
                    let _ = client
                        .request(
                            "session/rename",
                            json!({
                                "sessionId": backing,
                                "name": title,
                                "cwd": cwd,
                                "unnamedOnly": true
                            }),
                        )
                        .await;
                });
            }
            RuntimeKind::OpenCode | RuntimeKind::Antigravity => {}
        }
    }

    /// Guesses the next prompt after a Codex turn; see
    /// [`crate::app_server::spawn_prompt_suggestion`].
    pub fn suggest_codex_prompt(
        &self,
        thread_id: &str,
        turn_id: &str,
        done: impl FnOnce(Option<String>) + Send + 'static,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let client = self.client()?;
        let backing = self.backing_id(thread_id, RuntimeKind::Codex).ok()?;
        Some(crate::app_server::spawn_prompt_suggestion(
            client,
            backing,
            turn_id.to_owned(),
            done,
        ))
    }

    pub fn integration_client(&self, model: &str) -> Option<IntegrationClient> {
        if is_claude_model(model) {
            Some(IntegrationClient::Claude(self.claude.client()))
        } else if AcpAgent::of_model(model).is_some() {
            None
        } else {
            self.client().map(IntegrationClient::Codex)
        }
    }

    pub fn open_code_provider_api(&self) -> Option<crate::open_code::ProviderAuthServer> {
        self.open_code.as_ref().map(OpenCodeServer::provider_api)
    }

    pub async fn integration_request(
        &self,
        model: &str,
        method: &str,
        params: Value,
    ) -> Result<Value> {
        let params = self.integration_params(model, params)?;
        self.integration_client(model)
            .context(tr(
                "현재 provider는 플러그인 관리를 지원하지 않습니다.",
                "The current provider doesn't support plugin management.",
            ))?
            .request(method, params)
            .await
    }

    fn integration_params(&self, model: &str, mut params: Value) -> Result<Value> {
        if is_claude_model(model) {
            for key in ["threadId", "sessionId"] {
                let Some(visible) = params.get(key).and_then(Value::as_str) else {
                    continue;
                };
                if visible.is_empty() {
                    continue;
                }
                let backing = self.claude_thread_id(visible).context(tr(
                    "현재 대화의 Claude 세션이 아직 시작되지 않았습니다.",
                    "The Claude session for this conversation hasn't started yet.",
                ))?;
                params[key] = json!(backing);
            }
        }
        Ok(params)
    }

    fn codex_thread_params(&self, mut params: Value) -> Result<Value> {
        if let Some(visible) = params.get("threadId").and_then(Value::as_str)
            && !visible.is_empty()
        {
            params["threadId"] = json!(self.backing_id(visible, RuntimeKind::Codex)?);
        }
        Ok(params)
    }

    pub fn claude_thread_id(&self, visible: &str) -> Option<String> {
        if visible.is_empty() {
            return None;
        }
        let visible = self.canonical_visible(visible);
        match self.route(&visible) {
            Some(route) => route.claude_id,
            None => is_claude_thread(&visible).then(|| raw_thread_id(&visible).to_owned()),
        }
        .filter(|id| !id.is_empty())
        .map(|id| raw_thread_id(&id).to_owned())
        .filter(|id| !id.is_empty())
    }

    /// Releases only the live Claude query; all providers' transcripts and routes survive.
    /// Like stock, leaving never waits on work: a busy query stays alive in the bridge
    /// until a later session start finds it idle.
    pub async fn release_thread(&self, visible: &str) -> Result<()> {
        if visible.is_empty() {
            return Ok(());
        }
        let Some(backing) = self
            .route(&self.canonical_visible(visible))
            .and_then(|route| route.claude_id)
            .filter(|id| !raw_thread_id(id).is_empty())
        else {
            return Ok(());
        };
        self.claude
            .request(
                "session/release",
                json!({ "sessionId": raw_thread_id(&backing) }),
            )
            .await?;
        Ok(())
    }

    /// Stock `/clear` keeps background work in the same process and hands it, and
    /// its completion notices, to the new conversation. A Claude thread left with
    /// only such work does the same and returns the new thread; anything else is
    /// just released and the next prompt opens the session.
    pub async fn clear_thread(&self, visible: &str) -> Result<Option<Value>> {
        let route = self.route(&self.canonical_visible(visible));
        let Some((backing, cwd)) = route
            .filter(|route| route.active == RuntimeKind::Claude)
            .and_then(|route| route.claude_id.map(|id| (id, route.cwd)))
            .filter(|(id, _)| !raw_thread_id(id).is_empty())
        else {
            self.release_thread(visible).await?;
            return Ok(None);
        };
        let mut response = self
            .claude
            .request("session/clear", json!({ "sessionId": raw_thread_id(&backing) }))
            .await?;
        if response.get("thread").is_none() {
            return Ok(None);
        }
        self.register_claude_response(&mut response, cwd)?;
        Ok(Some(response))
    }

    /// 첫 프롬프트 전에는 스레드 id가 비어 있다. 빈 id를 그대로 넘기면 app-server가
    /// `invalid thread id`로 거절하므로 아직 스레드가 없다고 답한다.
    pub fn codex_thread_id(&self, visible: &str) -> Option<String> {
        let visible = self.canonical_visible(visible);
        self.route(&visible)
            .and_then(|route| route.codex_id)
            .or_else(|| {
                (!visible.is_empty() && !is_claude_thread(&visible) && !visible.starts_with("ses_"))
                    .then_some(visible)
            })
    }

    pub fn active_codex_thread_id(&self, visible: &str) -> Option<String> {
        (self.route_kind(visible) == RuntimeKind::Codex)
            .then(|| self.codex_thread_id(visible))
            .flatten()
    }

    /// Whether a thread would resume into Codex. A relaunch knows nothing about the
    /// session it is about to restore beyond its id, and the answer decides whether
    /// the Codex app-server has to be up before the model and session lists are read.
    pub fn thread_is_codex(&self, visible: &str) -> bool {
        self.route_kind(visible) == RuntimeKind::Codex
    }

    /// Starts the runtime `target` resumes into and returns the id to resume it by.
    pub async fn prepare_resume_runtime(&mut self, target: &str) -> Result<String> {
        let visible = self.canonical_visible(target);
        let left_claude = self.leave_missing_claude_session(&visible).await;
        match self.route_kind(&visible) {
            RuntimeKind::Codex => self.start_codex().await,
            RuntimeKind::OpenCode => self.ensure_open_code().await.map(|_| ()),
            RuntimeKind::Antigravity => self.ensure_antigravity().await.map(|_| ()),
            RuntimeKind::Claude => Ok(()),
        }?;
        // A mixed session's visible history may need both native transcripts for
        // the first resume after this feature is installed. Claude is always
        // available through the bridge; starting Codex here makes the fallback
        // migration possible even when Claude is the active provider. Failure is
        // deliberately non-fatal: a newer session-history sidecar can restore the
        // visible transcript without the inactive runtime.
        if self.is_mixed_provider_route(&visible) && self.codex.is_none() {
            let _ = self.start_codex().await;
        }
        // 없는 Claude 세션의 id는 이제 어느 대화도 가리키지 않는다.
        Ok(if left_claude { visible } else { target.to_owned() })
    }

    /// 다른 런타임에서 Claude로 옮긴 직후 끊기면 연결 기록은 Claude를 가리키는데 대화는
    /// 저장되지 않아 방이 열리지 않는다. 이때 마지막으로 쓴 다른 런타임으로 되돌린다.
    async fn leave_missing_claude_session(&self, visible: &str) -> bool {
        let Some(mut route) = self.route(visible).filter(|route| route.active == RuntimeKind::Claude) else {
            return false;
        };
        let Some(claude_id) = route.claude_id.take() else { return false };
        let Some(previous) = latest_stored_runtime(&route) else { return false };
        // 읽기 오류는 대화가 없다는 뜻이 아니므로 연결을 그대로 둔다.
        let missing = self
            .claude
            .request("session/history", json!({ "sessionId": claude_id, "cwd": route.cwd }))
            .await
            .is_ok_and(|history| history["data"].as_array().is_some_and(Vec::is_empty));
        if !missing {
            return false;
        }
        route.active = previous;
        // 다음에 Claude로 옮기면 새 세션이므로 앞 대화를 처음부터 넘겨받아야 한다.
        route.claude_seen_through = 0;
        route.touch();
        // 런타임이 하나만 남으면 평소 저장에서 빠지므로 직접 덮어쓴다. 실패해도 다음에 열 때 다시 되돌린다.
        if let Some(path) = self.route_store_path.as_deref() {
            let _ = merge_routes(path, [(&visible.to_owned(), &route)]);
        }
        self.routes.lock().expect("routes mutex").insert(visible.to_owned(), route);
        self.refresh_aliases();
        let previous = previous.label();
        self.pending_events.lock().expect("pending events mutex").push_back(ServerEvent::Notification {
            method: "warning".to_owned(),
            params: json!({ "message": tr(
                format!("Claude 대화가 저장되기 전에 끊겨 이전 {previous} 대화를 열었습니다. Claude에 보낸 질문은 다시 보내세요."),
                format!("The Claude conversation ended before it was saved, so the earlier {previous} conversation was opened. Send your Claude prompt again."),
            ) }),
        });
        true
    }

    pub async fn provider_catalog(&mut self) -> Result<Value> {
        self.ensure_open_code().await?.provider_catalog().await
    }

    pub async fn set_provider_api_key(
        &mut self,
        provider_id: &str,
        key: &str,
        inputs: &std::collections::BTreeMap<String, String>,
    ) -> Result<()> {
        self.ensure_open_code()
            .await?
            .set_provider_api_key(provider_id, key, inputs)
            .await
    }

    pub async fn authorize_provider_oauth(
        &mut self,
        provider_id: &str,
        method: usize,
        inputs: &std::collections::BTreeMap<String, String>,
    ) -> Result<Value> {
        self.ensure_open_code()
            .await?
            .authorize_provider_oauth(provider_id, method, inputs)
            .await
    }

    pub async fn complete_provider_oauth(
        &mut self,
        provider_id: &str,
        method: usize,
        code: Option<&str>,
    ) -> Result<()> {
        self.ensure_open_code()
            .await?
            .complete_provider_oauth(provider_id, method, code)
            .await
    }

    pub fn has_open_code(&self) -> bool {
        self.open_code.is_some()
    }

    pub async fn start_open_code(&mut self) -> Result<()> {
        self.ensure_open_code().await.map(|_| ())
    }

    /// Starts OpenCode to ask it, since 2.x credentials never reach `auth.json`.
    pub async fn open_code_connected(&mut self) -> bool {
        match self.ensure_open_code().await {
            Ok(open_code) => open_code.provider_connected().await,
            Err(_) => false,
        }
    }

    pub fn respond(&self, id: Value, result: Value) -> Result<()> {
        if is_claude_request_id(&id) {
            self.claude.respond(id, result)
        } else if let Some(agent) = AcpAgent::of_request(&id) {
            self.acp(agent.into())?.respond(id, result)
        } else {
            self.codex()?.respond(id, result)
        }
    }

    pub fn respond_error(&self, id: Value, code: i64, message: &str) -> Result<()> {
        if is_claude_request_id(&id) {
            self.claude.respond_error(id, code, message)
        } else if let Some(agent) = AcpAgent::of_request(&id) {
            self.acp(agent.into())?.respond_error(id, code, message)
        } else {
            self.codex()?.respond_error(id, code, message)
        }
    }

    pub async fn next_event(&mut self) -> Option<ServerEvent> {
        if let Some(pending) = self
            .pending_events
            .lock()
            .expect("pending events mutex")
            .pop_front()
        {
            return Some(pending);
        }
        let (source, event) = tokio::select! {
            event = async { self.codex.as_mut().expect("checked").next_event().await }, if self.codex.is_some() =>
                (RuntimeKind::Codex, event),
            event = async { self.open_code.as_mut().expect("checked").next_event().await }, if self.open_code.is_some() =>
                (RuntimeKind::OpenCode, event),
            event = async { self.antigravity.as_mut().expect("checked").next_event().await }, if self.antigravity.is_some() =>
                (RuntimeKind::Antigravity, event),
            event = self.claude.next_event() => (RuntimeKind::Claude, event),
        };
        if source == RuntimeKind::Codex
            && (event.is_none() || matches!(event, Some(ServerEvent::Closed(_))))
        {
            let detail = match event {
                Some(ServerEvent::Closed(detail)) => detail,
                _ => tr("Codex app-server 이벤트 채널이 종료되었습니다.", "The Codex app-server event channel closed.")
                    .to_owned(),
            };
            self.codex_unavailable_reason = Some(detail.clone());
            if let Some(codex) = self.codex.take() {
                tokio::spawn(codex.shutdown());
            }
            return Some(ServerEvent::ProviderUnavailable {
                provider: "Codex".to_owned(),
                message: detail,
            });
        }
        if source.is_acp()
            && (event.is_none() || matches!(event, Some(ServerEvent::Closed(_))))
        {
            let detail = match event {
                Some(ServerEvent::Closed(detail)) => detail,
                _ => {
                    let label = source.label();
                    tr(
                        format!("{label} ACP 이벤트 채널이 종료되었습니다."),
                        format!("The {label} ACP event channel closed."),
                    )
                }
            };
            let server = if source == RuntimeKind::OpenCode { &mut self.open_code } else { &mut self.antigravity };
            if let Some(server) = server.take() {
                tokio::spawn(server.shutdown());
            }
            return Some(ServerEvent::ProtocolWarning(detail));
        }
        if source == RuntimeKind::Claude
            && (event.is_none() || matches!(event, Some(ServerEvent::Closed(_))))
        {
            let detail = match event {
                Some(ServerEvent::Closed(detail)) => detail,
                _ => tr("Claude SDK 이벤트 채널이 종료되었습니다.", "The Claude SDK event channel closed.").to_owned(),
            };
            // The turn that was running will never get its `turn/completed`; the
            // screen ends it from this notice instead of waiting forever.
            self.pending_events
                .lock()
                .expect("pending events mutex")
                .push_back(ServerEvent::Notification {
                    method: "claude/bridge/closed".to_owned(),
                    params: json!({ "message": detail }),
                });
            return Some(ServerEvent::ProtocolWarning(detail));
        }
        event.map(|event| {
            let event = self.absorb_claude_rebind(event);
            self.rewrite_event(event)
        })
    }

    /// The Claude bridge renames a session when the CLI persists it under an id other
    /// than the one the bridge proposed. The route has to follow, or every later
    /// `session/history`, `session/resume`, and DevezCode `-r` would key off an id
    /// with no transcript behind it. Only the backing id moves here — whether that
    /// changes the id the thread resumes from is `note_resume_id`'s call, since a room
    /// whose turns have moved to Codex resumes from its rollout either way.
    fn absorb_claude_rebind(&self, event: ServerEvent) -> ServerEvent {
        let ServerEvent::Notification { method, params } = &event else {
            return event;
        };
        if method != "claude/session/rebound" {
            return event;
        }
        let Some(previous) = params.get("threadId").and_then(Value::as_str) else {
            return event;
        };
        let Some(next) = params.get("newThreadId").and_then(Value::as_str) else {
            return event;
        };
        let previous_backing = raw_thread_id(previous).to_owned();
        let next_backing = raw_thread_id(next).to_owned();
        if previous_backing == next_backing {
            return event;
        }
        let visible = self.visible_id(&previous_backing, previous);
        let route = self.route(&visible);
        let cwd = route
            .as_ref()
            .map(|route| route.cwd.clone())
            .unwrap_or_else(|| self.cwd.clone());
        self.register_route(
            &visible,
            route
                .as_ref()
                .map(|route| route.active)
                .unwrap_or(RuntimeKind::Claude),
            route.as_ref().and_then(|route| route.codex_id.clone()),
            route.as_ref().and_then(|route| route.open_code_id.clone()),
            Some(next_backing),
            cwd,
        );
        event
    }

    pub async fn shutdown(self) {
        let Self {
            codex,
            picker_codex,
            picker_claude,
            open_code,
            antigravity,
            claude,
            writes,
            ..
        } = self;
        drop(picker_claude);
        tokio::join!(
            writes.flush(),
            discard_picker_codex(picker_codex),
            async move {
                if let Some(codex) = codex {
                    codex.shutdown().await;
                }
            },
            async move {
                if let Some(open_code) = open_code {
                    open_code.shutdown().await;
                }
            },
            async move {
                if let Some(antigravity) = antigravity {
                    antigravity.shutdown().await;
                }
            },
            claude.shutdown()
        );
    }

    fn open_code(&self) -> Result<&OpenCodeServer> {
        self.open_code
            .as_ref()
            .context(tr(
                "OpenCode가 설치되어 있지 않거나 ACP를 시작할 수 없습니다.",
                "OpenCode isn't installed or can't start ACP.",
            ))
    }

    fn acp(&self, kind: RuntimeKind) -> Result<&OpenCodeServer> {
        if kind != RuntimeKind::Antigravity {
            return self.open_code();
        }
        self.antigravity.as_ref().context(tr(
            "Antigravity에 연결되어 있지 않습니다. /provider에서 Antigravity를 선택하세요.",
            "Antigravity isn't connected. Choose Antigravity in /provider.",
        ))
    }

    async fn ensure_antigravity(&mut self) -> Result<&OpenCodeServer> {
        if self.antigravity.is_none() {
            let started = async {
                let server = OpenCodeServer::spawn_antigravity(Path::new("agy"), &self.cwd).await?;
                if let Err(error) = server.initialize().await {
                    server.shutdown().await;
                    return Err(error);
                }
                Ok(server)
            };
            self.antigravity = Some(started.await.context(tr(
                "Antigravity CLI(`agy`) 1.5.0 이상이 필요합니다. 설치하거나 터미널에서 `agy update`를 실행하세요.",
                "Antigravity CLI (`agy`) 1.5.0 or later is required. Install it or run `agy update` in a terminal.",
            ))?);
        }
        self.acp(RuntimeKind::Antigravity)
    }

    fn codex(&self) -> Result<&AppServer> {
        self.codex
            .as_ref()
            .context(tr(
                "Codex app-server를 사용할 수 없습니다. Claude provider를 사용하세요.",
                "The Codex app-server is unavailable. Use the Claude provider.",
            ))
    }

    async fn ensure_open_code(&mut self) -> Result<&OpenCodeServer> {
        if !crate::open_code::PROVIDER_ENABLED {
            anyhow::bail!(tr(
                "OpenCode provider는 현재 비활성화되어 있습니다.",
                "The OpenCode provider is currently disabled.",
            ));
        }
        if self.open_code.is_none() {
            let mut open_code = OpenCodeServer::spawn(&self.open_code_path, &self.cwd).await?;
            open_code.computer_mcp = self.claude.computer_mcp();
            if let Err(error) = open_code.initialize().await {
                open_code.shutdown().await;
                return Err(error);
            }
            self.open_code = Some(open_code);
        }
        self.open_code()
    }

    fn register_codex_response(&self, response: &Value) {
        let Some(id) = response
            .get("id")
            .or_else(|| response.pointer("/thread/id"))
            .and_then(Value::as_str)
        else {
            return;
        };
        let cwd = response
            .get("cwd")
            .or_else(|| response.pointer("/thread/cwd"))
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .unwrap_or_else(|| self.cwd.clone());
        self.register_route(id, RuntimeKind::Codex, Some(id.to_owned()), None, None, cwd);
    }

    fn register_codex_response_as(&self, mut response: Value, visible: &str) -> Value {
        let Some(backing) = response
            .get("id")
            .or_else(|| response.pointer("/thread/id"))
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        else {
            return response;
        };
        let cwd = response
            .get("cwd")
            .or_else(|| response.pointer("/thread/cwd"))
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .or_else(|| self.route(visible).map(|route| route.cwd))
            .unwrap_or_else(|| self.cwd.clone());
        response["id"] = json!(visible);
        if response.get("thread").is_some_and(Value::is_object) {
            response["thread"]["id"] = json!(visible);
        }
        let route = self.route(visible);
        self.register_route(
            visible,
            RuntimeKind::Codex,
            Some(backing),
            route.as_ref().and_then(|route| route.open_code_id.clone()),
            route.as_ref().and_then(|route| route.claude_id.clone()),
            cwd,
        );
        response
    }

    fn register_claude_response(&self, response: &mut Value, cwd: PathBuf) -> Result<()> {
        self.register_claude_response_as(response, cwd, None)
    }

    fn register_claude_response_as(
        &self,
        response: &mut Value,
        cwd: PathBuf,
        visible: Option<&str>,
    ) -> Result<()> {
        let backing = response
            .get("id")
            .or_else(|| response.pointer("/thread/id"))
            .and_then(Value::as_str)
            .context(tr("Claude 세션 응답에 id가 없습니다.", "The Claude session response has no id."))?
            .to_owned();
        let visible = visible
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| visible_thread_id(&backing));
        response["id"] = json!(visible);
        if response.get("thread").is_some_and(Value::is_object) {
            response["thread"]["id"] = json!(visible);
        }
        let route = self.route(&visible);
        self.register_route(
            &visible,
            RuntimeKind::Claude,
            route.as_ref().and_then(|route| route.codex_id.clone()),
            route.as_ref().and_then(|route| route.open_code_id.clone()),
            Some(backing),
            cwd,
        );
        Ok(())
    }

    fn register_route(
        &self,
        visible: &str,
        active: RuntimeKind,
        codex_id: Option<String>,
        open_code_id: Option<String>,
        claude_id: Option<String>,
        cwd: PathBuf,
    ) {
        self.update_route(visible, active, codex_id, open_code_id, claude_id, cwd);
        self.refresh_aliases();
        if self.route(visible).is_some_and(|route| route.is_worth_storing()) {
            self.persist_routes();
        }
    }

    /// 새 ACP 세션을 화면의 대화로 등록한다.
    fn register_acp_response(&self, kind: RuntimeKind, mut response: Value, cwd: PathBuf) -> Result<(String, Value)> {
        let backing = response
            .get("id")
            .and_then(Value::as_str)
            .with_context(|| {
                let label = kind.label();
                tr(format!("{label} 세션 응답에 id가 없습니다."), format!("The {label} session response has no id."))
            })?
            .to_owned();
        let visible = if kind == RuntimeKind::Antigravity {
            format!("{ANTIGRAVITY_THREAD}{backing}")
        } else {
            backing.clone()
        };
        response["id"] = json!(visible);
        response["thread"]["id"] = json!(visible);
        self.register_acp_route(&visible, kind, backing, cwd);
        Ok((visible, response))
    }

    fn register_acp_route(&self, visible: &str, kind: RuntimeKind, backing: String, cwd: PathBuf) {
        let open_code_id = (kind == RuntimeKind::OpenCode).then(|| backing.clone());
        self.update_route(visible, kind, None, open_code_id, None, cwd);
        if kind == RuntimeKind::Antigravity
            && let Some(route) = self.routes.lock().expect("routes mutex").get_mut(visible)
        {
            route.antigravity_id = Some(backing);
        }
        self.refresh_aliases();
        if self.route(visible).is_some_and(|route| route.is_worth_storing()) {
            self.persist_routes();
        }
    }

    /// `register_route` without the save, for callers that record many routes in
    /// a row and save once at the end.
    fn update_route(
        &self,
        visible: &str,
        active: RuntimeKind,
        codex_id: Option<String>,
        open_code_id: Option<String>,
        claude_id: Option<String>,
        cwd: PathBuf,
    ) {
        {
            let mut routes = self.routes.lock().expect("routes mutex");
            let route = routes.entry(visible.to_owned()).or_insert(Route {
                active,
                codex_id: None,
                open_code_id: None,
                claude_id: None,
                cwd: cwd.clone(),
                codex_seen_through: 0,
                open_code_seen_through: 0,
                claude_seen_through: 0,
                claude_model: None,
                claude_effort: None,
                open_code_model: None,
                open_code_effort: None,
                antigravity_id: None,
                antigravity_seen_through: 0,
                updated_at: 0,
            });
            route.active = active;
            route.cwd = cwd;
            if let Some(id) = codex_id {
                route.codex_id = Some(id);
            }
            if let Some(id) = open_code_id {
                route.open_code_id = Some(id);
            }
            if let Some(id) = claude_id {
                route.claude_id = Some(id);
            }
            route.touch();
        }
        self.note_resume_id(visible);
    }

    fn refresh_aliases(&self) {
        let aliases = route_aliases(&self.routes.lock().expect("routes mutex"));
        *self.aliases.lock().expect("aliases mutex") = aliases;
    }

    /// Raises a rebind notice when the id that resumes this thread stops being the
    /// thread's own id — a Claude-named room whose turns moved to Codex keeps its
    /// visible id, but the conversation now lives in a Codex rollout, and that is the
    /// id `/resume` and the DevezCode session file have to carry.
    fn note_resume_id(&self, visible: &str) {
        let Some(resume) = self.route(visible).as_ref().and_then(resume_id_for) else {
            return;
        };
        {
            let mut published = self.resume_ids.lock().expect("resume ids mutex");
            let previous = published
                .get(visible)
                .map(String::as_str)
                .unwrap_or(visible);
            if previous == resume {
                published.insert(visible.to_owned(), resume);
                return;
            }
            published.insert(visible.to_owned(), resume.clone());
        }
        self.pending_events
            .lock()
            .expect("pending events mutex")
            .push_back(ServerEvent::Notification {
                method: "thread/rebound".to_owned(),
                params: json!({ "threadId": visible, "newThreadId": resume }),
            });
    }

    /// The id a later launch has to pass to `-r` for this thread.
    pub fn resume_id(&self, visible: &str) -> String {
        self.route(visible)
            .as_ref()
            .and_then(resume_id_for)
            .unwrap_or_else(|| visible.to_owned())
    }

    /// Persists the portable transcript after a completed turn. Native Claude and
    /// Codex sessions remain the preferred history sources, while OpenCode and
    /// mixed sessions use this sidecar to restore their visible transcript.
    pub fn persist_provider_handoff(&self, visible: &str, snapshot: ProviderHandoff) {
        let Some(path) = provider_history_path(visible) else {
            return;
        };
        self.writes.enqueue(path, SessionWrite::History(snapshot), self.pending_events.clone());
    }

    fn saved_history(&self, visible: &str) -> Option<Value> {
        let path = provider_history_path(visible)?;
        let pending = self.writes.pending.lock().unwrap().get(&path).cloned();
        if let Some(SessionWrite::History(snapshot)) = pending.as_deref() {
            return Some(provider_handoff_history_page(snapshot));
        }
        load_provider_handoff(visible).as_ref().map(provider_handoff_history_page)
    }

    /// 계획이 바뀔 때마다 남긴다. Codex rollout에는 보조 함수로 낸 계획 갱신이 없어,
    /// 턴 도중 종료돼도 재개 때 마지막 갱신을 되살리려면 이 기록이 필요하다.
    pub fn persist_plan_record(&self, visible: &str, record: &Value) {
        if let Some(path) = plan_record_path(visible) {
            let _ = save_plan_record(&path, record);
        }
    }

    pub fn saved_plan_record(visible: &str) -> Option<Value> {
        load_plan_record(&plan_record_path(visible)?)
    }

    /// Records a session a listing found. The listing saves once after its last
    /// session: each save rereads, merges and rewrites the whole shared store
    /// under its lock, and a listing of a hundred sessions used to do that a
    /// hundred times while the picker waited.
    fn register_discovered_route(
        &self,
        visible: &str,
        kind: RuntimeKind,
        backing: &str,
        cwd: PathBuf,
    ) -> bool {
        let existing = self.route(visible);
        if existing.as_ref().is_some_and(|route| {
            let known = match kind {
                RuntimeKind::Codex => route.codex_id.as_deref(),
                RuntimeKind::Claude => route.claude_id.as_deref(),
                RuntimeKind::OpenCode | RuntimeKind::Antigravity => route.acp_id(kind).map(String::as_str),
            };
            known == Some(backing) && route.cwd == cwd
        }) {
            return false;
        }
        let active = existing.as_ref().map(|route| route.active).unwrap_or(kind);
        let mut codex_id = existing.as_ref().and_then(|route| route.codex_id.clone());
        let mut open_code_id = existing
            .as_ref()
            .and_then(|route| route.open_code_id.clone());
        let mut claude_id = existing.as_ref().and_then(|route| route.claude_id.clone());
        match kind {
            RuntimeKind::Codex => codex_id = Some(backing.to_owned()),
            RuntimeKind::OpenCode => open_code_id = Some(backing.to_owned()),
            RuntimeKind::Claude => claude_id = Some(backing.to_owned()),
            // `agy_` 접두사만으로 다시 열 수 있어 기록하지 않는다.
            RuntimeKind::Antigravity => return false,
        }
        self.update_route(visible, active, codex_id, open_code_id, claude_id, cwd);
        true
    }

    fn visible_id(&self, backing: &str, fallback: &str) -> String {
        self.aliases
            .lock()
            .expect("aliases mutex")
            .get(backing)
            .cloned()
            .unwrap_or_else(|| fallback.to_owned())
    }

    fn persist_routes(&self) {
        let Some(path) = self.route_store_path.as_deref() else {
            return;
        };
        self.writes.enqueue(path.to_owned(), SessionWrite::Routes(self.routes.clone()), self.pending_events.clone());
    }

    pub fn needs_handoff(&self, visible: &str, model: &str) -> bool {
        let previous = self.route_kind(visible);
        selected_runtime(Some(model), previous) != previous
    }

    fn route(&self, visible: &str) -> Option<Route> {
        self.routes
            .lock()
            .expect("routes mutex")
            .get(visible)
            .cloned()
    }

    fn is_mixed_provider_route(&self, visible: &str) -> bool {
        let visible = self.canonical_visible(visible);
        self.route(&visible)
            .is_some_and(|route| route.has_claude_codex_backings())
    }

    /// Reads both native histories for a legacy mixed route that has no visible
    /// transcript sidecar yet. Newer turns are persisted from the rendered
    /// transcript, while this path gives existing sessions a one-time migration
    /// instead of dropping the inactive provider's turns on resume.
    async fn mixed_provider_history(&self, visible: &str, params: &Value) -> Result<Value> {
        let route = self
            .route(visible)
            .context(tr("혼합 provider 라우트를 찾을 수 없습니다.", "Can't find the mixed provider route."))?;
        let cwd = route.cwd.clone();
        let active = route.active;

        let claude_turns = match self
            .claude
            .request(
                "session/history",
                json!({
                    "sessionId": route
                        .claude_id
                        .as_deref()
                        .context(tr(
                            "혼합 라우트에 Claude 세션 ID가 없습니다.",
                            "The mixed route has no Claude session ID.",
                        ))?,
                    "cwd": cwd
                }),
            )
            .await
        {
            Ok(mut response) => response
                .get_mut("data")
                .and_then(Value::as_array_mut)
                .map(std::mem::take)
                .unwrap_or_default(),
            Err(error) if active == RuntimeKind::Claude => return Err(error),
            Err(_) => Vec::new(),
        };

        let codex_turns = match route.codex_id.as_deref() {
            Some(backing) if self.codex.is_some() => {
                match self.codex_history(params, backing).await {
                    Ok(turns) => turns,
                    Err(error) if active == RuntimeKind::Codex => return Err(error),
                    Err(_) => Vec::new(),
                }
            }
            _ if active == RuntimeKind::Codex => {
                return Err(anyhow::anyhow!(tr(
                    "혼합 라우트의 Codex runtime을 시작하지 못했습니다.",
                    "Couldn't start the Codex runtime for the mixed route.",
                )));
            }
            _ => Vec::new(),
        };

        Ok(json!({
            "data": merge_provider_turns(
                claude_turns
                    .into_iter()
                    .chain(codex_turns)
                    .collect(),
            ),
            "nextCursor": null
        }))
    }

    async fn codex_history(&self, params: &Value, backing: &str) -> Result<Vec<Value>> {
        let mut turns = Vec::new();
        let mut cursor = None;
        let mut seen = HashSet::new();

        loop {
            let mut request = params.clone();
            request["threadId"] = json!(backing);
            if let Some(cursor) = cursor.as_deref() {
                request["cursor"] = json!(cursor);
            } else if let Some(object) = request.as_object_mut() {
                object.remove("cursor");
            }
            let mut page = self.codex()?.request("thread/turns/list", request).await?;
            if let Some(data) = page.get_mut("data").and_then(Value::as_array_mut) {
                turns.append(data);
            }
            let next = page
                .get("nextCursor")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned);
            if next.as_ref().is_none_or(|value| !seen.insert(value.clone())) {
                break;
            }
            cursor = next;
        }
        Ok(turns)
    }

    /// DevezCode stores the active native backing id for a mixed room. Resolve
    /// that id back to the visible route before any provider branch runs, so a
    /// restart does not create a new Codex-only route and hide the Claude half.
    fn canonical_visible(&self, id: &str) -> String {
        if self.route(id).is_some() {
            return id.to_owned();
        }
        let backing = raw_thread_id(id);
        self.aliases
            .lock()
            .expect("aliases mutex")
            .get(backing)
            .cloned()
            .unwrap_or_else(|| id.to_owned())
    }

    fn route_kind(&self, visible: &str) -> RuntimeKind {
        let visible = self.canonical_visible(visible);
        self.route(&visible)
            .map(|route| route.active)
            .unwrap_or_else(|| id_runtime(&visible))
    }

    // 같은 턴의 모델, 추론 수준, 인계 지점을 하나의 라우트 갱신으로 남긴다.
    fn note_selection(&self, visible: &str, model: Option<&str>, effort: Option<&str>, seen: Option<(RuntimeKind, u64)>) {
        let mut routes = self.routes.lock().expect("routes mutex");
        let Some(route) = routes.get_mut(visible) else { return };
        let mut changed = false;
        if let Some((previous, block)) = seen {
            for kind in [previous, route.active] {
                if block > route.seen_through(kind) {
                    route.note_seen_through(kind, block);
                    changed = true;
                }
            }
        }
        let selection = match route.active {
            RuntimeKind::Claude => Some((&mut route.claude_model, &mut route.claude_effort, model.filter(|m| is_claude_model(m)))),
            RuntimeKind::OpenCode => Some((&mut route.open_code_model, &mut route.open_code_effort, model.filter(|m| is_open_code_model(m)))),
            RuntimeKind::Codex | RuntimeKind::Antigravity => None,
        };
        if let Some((saved_model, saved_effort, requested)) = selection {
            for (saved, new) in [(saved_model, requested), (saved_effort, effort)] {
                if let Some(value) = new.filter(|v| !v.is_empty()) && saved.as_deref() != Some(value) {
                    *saved = Some(value.to_owned());
                    changed = true;
                }
            }
        }
        if changed && route.is_worth_storing() {
            route.touch();
            drop(routes);
            self.persist_routes();
        }
    }

    fn restore_active_route(&self, visible: &str, active: RuntimeKind) {
        {
            if let Some(route) = self.routes.lock().expect("routes mutex").get_mut(visible) {
                route.active = active;
                route.touch();
            }
        }
        self.persist_routes();
        self.note_resume_id(visible);
    }

    fn backing_id(&self, visible: &str, kind: RuntimeKind) -> Result<String> {
        let visible = self.canonical_visible(visible);
        let route = self.route(&visible);
        let backing = match kind {
            RuntimeKind::Codex => route.and_then(|route| route.codex_id),
            RuntimeKind::OpenCode | RuntimeKind::Antigravity => {
                route.and_then(|route| route.acp_id(kind).cloned())
            }
            RuntimeKind::Claude => route.and_then(|route| route.claude_id),
        };
        backing
            .or_else(|| {
                (self.route_kind(&visible) == kind)
                    .then(|| visible.strip_prefix(ANTIGRAVITY_THREAD).unwrap_or(&visible).to_owned())
            })
            .with_context(|| {
                tr(
                    format!("세션 `{visible}`의 런타임 연결을 찾을 수 없습니다."),
                    format!("Can't find the runtime connection for session `{visible}`."),
                )
            })
    }

    async fn ensure_acp_route(
        &self,
        visible: &str,
        kind: RuntimeKind,
        params: &Value,
    ) -> Result<(String, Option<String>)> {
        let model = params
            .get("model")
            .and_then(Value::as_str)
            .filter(|model| AcpAgent::of_model(model).map(RuntimeKind::from) == Some(kind))
            .map(ToOwned::to_owned);
        if let Some(route) = self.route(visible)
            && let Some(backing) = route.acp_id(kind).cloned()
        {
            if route.active != kind {
                self.register_acp_route(visible, kind, backing.clone(), route.cwd);
            }
            return Ok((backing, model));
        }
        let label = kind.label();
        let model = model.with_context(|| tr(
            format!("{label} 런타임으로 전환할 모델이 없습니다."),
            format!("There is no model to switch to on the {label} runtime."),
        ))?;
        let cwd = self
            .route(visible)
            .map(|route| route.cwd)
            .or_else(|| request_cwd(params))
            .unwrap_or_else(|| self.cwd.clone());
        let response = self
            .acp(kind)?
            .start_session(&cwd, &model, params.get("effort").and_then(Value::as_str))
            .await?;
        let backing = response
            .get("id")
            .and_then(Value::as_str)
            .with_context(|| tr(
                format!("{label} 전환 세션에 id가 없습니다."),
                format!("The {label} switch session has no id."),
            ))?
            .to_owned();
        self.register_acp_route(visible, kind, backing.clone(), cwd);
        Ok((backing, None))
    }

    async fn ensure_codex_route(&self, visible: &str, params: &Value) -> Result<String> {
        if let Some(route) = self.route(visible)
            && let Some(backing) = route.codex_id
        {
            if route.active == RuntimeKind::Codex {
                return Ok(backing);
            }
            self.register_route(
                visible,
                RuntimeKind::Codex,
                Some(backing.clone()),
                route.open_code_id,
                route.claude_id,
                route.cwd,
            );
            return Ok(backing);
        }
        let cwd = self
            .route(visible)
            .map(|route| route.cwd)
            .unwrap_or_else(|| self.cwd.clone());
        let model = params.get("model").and_then(Value::as_str);
        let response = self
            .codex()?
            .request("thread/start", switched_codex_params(&cwd, model))
            .await?;
        let backing = response
            .get("id")
            .or_else(|| response.pointer("/thread/id"))
            .and_then(Value::as_str)
            .context(tr("Codex 전환 세션에 id가 없습니다.", "The Codex switch session has no id."))?
            .to_owned();
        let open_code_id = self.route(visible).and_then(|route| route.open_code_id);
        let claude_id = self.route(visible).and_then(|route| route.claude_id);
        self.register_route(
            visible,
            RuntimeKind::Codex,
            Some(backing.clone()),
            open_code_id,
            claude_id,
            cwd,
        );
        Ok(backing)
    }

    /// 브리지가 끊겼다 다시 뜨면 세션 목록이 비어 이어 말하기가 실패한다.
    /// 그때만 전사에서 세션을 되살린 뒤 한 번 다시 보내 대화를 잇는다.
    async fn claude_turn(
        &self,
        visible: &str,
        backing: &str,
        method: &str,
        mut payload: Value,
        params: &Value,
    ) -> Result<Value> {
        match self.claude.request(method, payload.clone()).await {
            Err(error) if is_missing_claude_session(&error) => error,
            other => return other,
        };
        let route = self.route(visible);
        let cwd = route
            .as_ref()
            .map(|route| route.cwd.clone())
            .unwrap_or_else(|| self.cwd.clone());
        // 되살리는 것은 새 세션을 여는 것과 같다. 이어 말하기 요청에는 지침도
        // 모델도 실리지 않으므로, 여기서 다시 채우지 않으면 DevezVibe 규칙이
        // 빠진 채로 세션이 열리고 고른 모델도 기본값으로 되돌아간다.
        let mut opening = params.clone();
        opening["claudeDeveloperInstructions"] = json!(crate::CLAUDE_DEVEZ_INSTRUCTIONS);
        apply_remembered_claude_selection(&mut opening, route.as_ref());
        let mut request = claude_session_params(&opening, &cwd, Some(backing));
        if opening.get("model").and_then(Value::as_str).is_none() {
            // 기억한 모델이 없으면 기본값 대신 비워, 전사의 마지막 모델로 연다.
            request["model"] = Value::Null;
        }
        let mut resumed = self.claude.request("session/resume", request).await?;
        self.register_claude_response_as(&mut resumed, cwd, Some(visible))?;
        // 재개가 다른 id에 붙을 수 있으니 실제로 살아난 세션으로 보낸다.
        payload["sessionId"] = json!(self.backing_id(visible, RuntimeKind::Claude)?);
        self.claude.request(method, payload).await
    }

    async fn ensure_claude_route(&self, visible: &str, params: &Value) -> Result<String> {
        if let Some(route) = self.route(visible)
            && let Some(backing) = route.claude_id
        {
            if route.active == RuntimeKind::Claude {
                return Ok(backing);
            }
            self.register_route(
                visible,
                RuntimeKind::Claude,
                route.codex_id,
                route.open_code_id,
                Some(backing.clone()),
                route.cwd,
            );
            return Ok(backing);
        }
        let cwd = self
            .route(visible)
            .map(|route| route.cwd)
            .unwrap_or_else(|| self.cwd.clone());
        let mut response = self
            .claude
            .request("session/start", claude_session_params(params, &cwd, None))
            .await?;
        let backing = response
            .get("id")
            .and_then(Value::as_str)
            .context(tr("Claude 전환 세션에 id가 없습니다.", "The Claude switch session has no id."))?
            .to_owned();
        let route = self.route(visible);
        self.register_route(
            visible,
            RuntimeKind::Claude,
            route.as_ref().and_then(|route| route.codex_id.clone()),
            route.as_ref().and_then(|route| route.open_code_id.clone()),
            Some(backing.clone()),
            cwd,
        );
        // The visible id intentionally remains the current UI thread when a model
        // switch creates this backing session. Only direct starts/resumes namespace it.
        response["id"] = json!(visible);
        Ok(backing)
    }

    fn rewrite_event(&self, mut event: ServerEvent) -> ServerEvent {
        match &mut event {
            ServerEvent::Notification { params, .. } | ServerEvent::Request { params, .. } => {
                if let Some(backing) = params
                    .get("threadId")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
                    && let Some(visible) = self
                        .aliases
                        .lock()
                        .expect("aliases mutex")
                        .get(&backing)
                        .cloned()
                {
                    params["threadId"] = json!(visible);
                }
            }
            _ => {}
        }
        event
    }
}

fn empty_list_response() -> Value {
    json!({ "data": [], "nextCursor": null })
}

async fn combined_model_catalog(
    codex: impl Future<Output = Result<Value>>,
    open_code: impl Future<Output = Option<Value>>,
    claude: impl Future<Output = Value>,
) -> Result<Value> {
    // 응답 순서에 따라 기본 모델이 달라지지 않도록 조회만 겹치고 기존 순서로 합친다.
    let (mut catalog, (open_code, claude)) = tokio::try_join!(
        biased;
        codex,
        async { Ok(tokio::join!(open_code, claude)) },
    )?;
    if let Some(target) = catalog.get_mut("data").and_then(Value::as_array_mut) {
        for mut source in open_code.into_iter().chain([claude]) {
            if let Some(models) = source.get_mut("data").and_then(Value::as_array_mut) {
                target.append(models);
            }
        }
    }
    Ok(catalog)
}

fn store_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or_default()
}

fn route_store_path() -> Option<PathBuf> {
    if let Some(app_data) = env::var_os("APPDATA") {
        return Some(
            PathBuf::from(app_data)
                .join("DevezVibe")
                .join("session-routes.json"),
        );
    }
    env::var_os("HOME").map(PathBuf::from).map(|home| {
        home.join(".config")
            .join("devez-vibe")
            .join("session-routes.json")
    })
}

fn provider_history_path(visible: &str) -> Option<PathBuf> {
    let root = env::var_os("APPDATA")
        .map(PathBuf::from)
        .map(|app_data| app_data.join("DevezVibe").join("session-history"))
        .or_else(|| {
            env::var_os("HOME").map(PathBuf::from).map(|home| {
                home.join(".config")
                    .join("devez-vibe")
                    .join("session-history")
            })
        })?;
    let encoded = visible
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    Some(root.join(format!("{encoded}.json")))
}

fn plan_record_path(visible: &str) -> Option<PathBuf> {
    provider_history_path(visible).map(|path| path.with_extension("plan.json"))
}

fn load_plan_record(path: &Path) -> Option<Value> {
    let data = fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&data)
        .ok()
        .filter(Value::is_object)
}

/// The runtime a thread id names on its own: Claude namespaces its sessions,
/// OpenCode prefixes `ses_`, Antigravity `agy_`, and everything else is a Codex thread. Only used when
/// the route store has nothing on the id — a session that never mixed runtimes.
fn id_runtime(visible: &str) -> RuntimeKind {
    if is_claude_thread(visible) {
        RuntimeKind::Claude
    } else if visible.starts_with("ses_") {
        RuntimeKind::OpenCode
    } else if visible.starts_with(ANTIGRAVITY_THREAD) {
        RuntimeKind::Antigravity
    } else {
        RuntimeKind::Codex
    }
}

/// 기록 파일은 실행 중인 이전 버전과 함께 쓰는데, 모르는 런타임 이름이 하나라도
/// 있으면 이전 버전은 파일 전체를 읽지 못한다. 그래서 Antigravity로 옮긴 대화는
/// 마지막으로 쓴 다른 런타임으로 남기고, 처음부터 Antigravity인 대화는 빼 둔다.
/// shortcut: 다시 열면 Antigravity가 아닌 그 런타임으로 이어진다, 이전 버전이 새 이름을 견디게 되면 그대로 저장한다.
fn stored_route(route: &Route) -> Option<Route> {
    let mut route = route.clone();
    if route.active == RuntimeKind::Antigravity {
        route.active = latest_stored_runtime(&route)?;
    }
    Some(route)
}

/// 기록 파일에 남는 런타임 가운데 이 대화가 마지막으로 쓴 것.
fn latest_stored_runtime(route: &Route) -> Option<RuntimeKind> {
    [
        (RuntimeKind::OpenCode, route.open_code_id.is_some()),
        (RuntimeKind::Codex, route.codex_id.is_some()),
        (RuntimeKind::Claude, route.claude_id.is_some()),
    ]
    .into_iter()
    .filter(|(_, present)| *present)
    .map(|(kind, _)| kind)
    .max_by_key(|kind| route.seen_through(*kind))
}

fn load_routes(path: &Path) -> HashMap<String, Route> {
    fs::read(path)
        .ok()
        .and_then(|data| serde_json::from_slice(&data).ok())
        .unwrap_or_default()
}

fn load_provider_handoff(visible: &str) -> Option<ProviderHandoff> {
    let path = provider_history_path(visible)?;
    let data = fs::read(path).ok()?;
    serde_json::from_slice::<Value>(&data)
        .ok()
        .and_then(ProviderHandoff::from_value)
}

fn save_routes(path: &Path, routes: &HashMap<String, Route>) -> Result<()> {
    merge_routes(path, routes.iter().filter(|(_, route)| route.is_worth_storing()))
}

fn merge_routes<'a>(path: &Path, routes: impl IntoIterator<Item = (&'a String, &'a Route)>) -> Result<()> {
    // Every room DevezCode opens runs its own dvz, and each one only knows its own
    // threads. Writing just this process's map would drop the sibling rooms' routes,
    // and a dropped route is a room that resumes into the wrong runtime's session.
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _lock = acquire_store_lock(path)?;
    let mut stored: HashMap<String, Route> = match fs::read(path) {
        Ok(data) => serde_json::from_slice(&data)?,
        Err(error) if error.kind() == ErrorKind::NotFound => HashMap::new(),
        Err(error) => return Err(error.into()),
    };
    for (visible, route) in routes {
        let Some(route) = stored_route(route) else { continue };
        let replace = stored.get(visible).is_none_or(|existing| {
            existing.updated_at == 0 || route.updated_at >= existing.updated_at
        });
        if replace {
            stored.insert(visible.clone(), route);
        }
    }
    write_locked_json(path, &stored)
}

fn save_provider_handoff(path: &Path, snapshot: &ProviderHandoff) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let _lock = acquire_store_lock(path)?;
    write_locked_json(path, snapshot)
}

fn save_plan_record(path: &Path, record: &Value) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    // 임시 파일로 통째로 교체하므로 잠금 없이 쓴다. 턴 도중 종료로 잠금 파일이 남으면
    // 다음 계획 갱신이 화면 스레드를 최대 6초 붙잡기 때문이다.
    write_locked_json(path, record)
}

fn write_locked_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("session-store.json");
    let temp = path.with_file_name(format!(".{file_name}.{}.tmp", process::id()));
    fs::write(&temp, bytes)?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(error.into());
    }
    Ok(())
}

struct StoreLock {
    path: PathBuf,
    _file: fs::File,
}

impl Drop for StoreLock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn acquire_store_lock(path: &Path) -> Result<StoreLock> {
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("session-store.json");
    let lock_path = path.with_file_name(format!("{file_name}.lock"));
    for _ in 0..240 {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&lock_path)
        {
            Ok(file) => {
                return Ok(StoreLock {
                    path: lock_path,
                    _file: file,
                });
            }
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                if fs::metadata(&lock_path)
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age > Duration::from_secs(600))
                {
                    let _ = fs::remove_file(&lock_path);
                    continue;
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let path = path.display();
    anyhow::bail!(tr(
        format!("세션 저장소 잠금 획득 시간이 초과되었습니다: {path}"),
        format!("Timed out acquiring the session store lock: {path}"),
    ))
}

fn route_aliases(routes: &HashMap<String, Route>) -> HashMap<String, String> {
    let mut aliases = HashMap::new();
    let mut ambiguous = HashSet::new();
    for (visible, route) in routes {
        for backing in [
            route.codex_id.as_ref(),
            route.open_code_id.as_ref(),
            route.claude_id.as_ref(),
            route.antigravity_id.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            // A thread whose own id names this session does not compete for it — it
            // is that session, under the other spelling of the same id. Without this
            // an ordinary resume left two claims on one backing id, the alias was
            // dropped as ambiguous, and every notification the runtime sent for that
            // session became unroutable: the host discards what it cannot place, so
            // the turn's output and its completion both disappeared.
            let names_backing = thread_names_session(visible, backing);
            if ambiguous.contains(backing) && !names_backing {
                continue;
            }
            match aliases.get(backing) {
                Some(previous) if previous != visible => {
                    if names_backing {
                        aliases.insert(backing.clone(), visible.clone());
                        ambiguous.remove(backing);
                    } else if !thread_names_session(previous, backing) {
                        aliases.remove(backing);
                        ambiguous.insert(backing.clone());
                    }
                }
                None => {
                    aliases.insert(backing.clone(), visible.clone());
                }
                _ => {}
            }
        }
    }
    aliases
}

/// Whether this visible thread is the backing session itself rather than a thread
/// that merely runs on it. Claude ids appear both bare and `claude:`-prefixed.
fn thread_names_session(visible: &str, backing: &str) -> bool {
    visible == backing || visible == visible_thread_id(backing)
}

/// The id that resumes each stored thread — the backing session of the runtime the
/// thread was last active on, in the form `-r` accepts.
fn route_resume_ids(routes: &HashMap<String, Route>) -> HashMap<String, String> {
    routes
        .iter()
        .filter_map(|(visible, route)| resume_id_for(route).map(|resume| (visible.clone(), resume)))
        .collect()
}

fn resume_id_for(route: &Route) -> Option<String> {
    match route.active {
        RuntimeKind::Claude => route.claude_id.as_deref().map(visible_thread_id),
        RuntimeKind::Codex => route.codex_id.clone(),
        RuntimeKind::OpenCode => route.open_code_id.clone(),
        RuntimeKind::Antigravity => stored_route(route).as_ref().and_then(resume_id_for),
    }
}

fn merge_provider_turns(turns: Vec<Value>) -> Vec<Value> {
    let mut indexed = turns.into_iter().enumerate().collect::<Vec<_>>();
    indexed.sort_by_key(|(index, turn)| (turn_timestamp(turn).unwrap_or(i64::MAX), *index));
    let mut seen = HashSet::new();
    indexed
        .into_iter()
        .filter_map(|(_, turn)| {
            let id = turn.get("id").and_then(Value::as_str);
            if let Some(id) = id
                && !seen.insert(id.to_owned())
            {
                return None;
            }
            Some(turn)
        })
        .collect()
}

fn turn_timestamp(turn: &Value) -> Option<i64> {
    for name in ["startedAt", "createdAt", "updatedAt"] {
        let Some(value) = turn.get(name) else {
            continue;
        };
        if let Some(timestamp) = value.as_i64() {
            return Some(timestamp);
        }
        if let Some(timestamp) = value.as_str()
            && let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp)
        {
            return Some(parsed.timestamp());
        }
    }
    None
}

fn provider_handoff_history_page(snapshot: &ProviderHandoff) -> Value {
    let mut turns = Vec::new();
    let mut current_turn = None;

    for entry in &snapshot.entries {
        let item = provider_handoff_item(entry);
        let starts_turn = entry.kind == "user" || current_turn.is_none();
        if starts_turn {
            let turn_id = format!("devez-handoff-turn-{}", entry.id);
            turns.push(json!({
                "id": turn_id,
                "status": "completed",
                "model": (entry.kind == "user").then_some(entry.title.clone()),
                "durationMs": entry.response_duration_ms,
                "completedAt": entry.response_finished_at,
                "items": [item]
            }));
            current_turn = Some(turns.len() - 1);
        } else if let Some(index) = current_turn
            && let Some(items) = turns[index].get_mut("items").and_then(Value::as_array_mut)
        {
            items.push(item);
        }
    }

    json!({ "data": turns, "nextCursor": null })
}

fn provider_handoff_item(entry: &ProviderHandoffEntry) -> Value {
    let id = format!("devez-handoff-item-{}", entry.id);
    match entry.kind.as_str() {
        "user" => json!({
            "id": id,
            "type": "userMessage",
            "model": entry.title,
            "content": [{ "type": "text", "text": entry.body }]
        }),
        "assistant" => json!({
            "id": id,
            "type": "agentMessage",
            "provider": if entry.title.is_empty() { "Devez Vibe" } else { &entry.title },
            "text": entry.body
        }),
        "reasoning" => json!({
            "id": id,
            "type": "reasoning",
            "summary": [entry.body]
        }),
        "plan" => json!({
            "id": id,
            "type": "plan",
            "text": entry.body
        }),
        "tool" if entry.title.starts_with("Shell ·") => json!({
            "id": id,
            "type": "commandExecution",
            "command": entry.title.trim_start_matches("Shell ·").trim(),
            "status": "completed",
            "aggregatedOutput": entry.body
        }),
        "tool" => json!({
            "id": id,
            "type": "agentMessage",
            "provider": entry.title,
            "text": entry.body
        }),
        "file_change" => json!({
            "id": id,
            "type": "agentMessage",
            "provider": "File change",
            "text": entry.body
        }),
        _ => json!({
            "id": id,
            "type": "agentMessage",
            "provider": entry.title,
            "text": entry.body
        }),
    }
}

fn session_cwd(session: &Value, fallback: &Path) -> PathBuf {
    session
        .get("cwd")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .unwrap_or_else(|| fallback.to_path_buf())
}

fn session_updated_at(session: &Value) -> u64 {
    session
        .get("updatedAt")
        .and_then(Value::as_u64)
        .unwrap_or_default()
}

fn merge_session(sessions: &mut Vec<Value>, session: Value) {
    let Some(id) = session.get("id").and_then(Value::as_str) else {
        sessions.push(session);
        return;
    };
    if let Some(existing) = sessions
        .iter_mut()
        .find(|existing| existing.get("id").and_then(Value::as_str) == Some(id))
    {
        if session_updated_at(&session) >= session_updated_at(existing) {
            *existing = session;
        }
    } else {
        sessions.push(session);
    }
}

pub fn read_provider_config() -> String {
    provider_config_path()
        .and_then(|path| fs::read_to_string(path).ok())
        .unwrap_or_default()
}

fn provider_default_write(params: &Value) -> Result<bool> {
    let Some(key) = params.get("keyPath").and_then(Value::as_str) else {
        return Ok(false);
    };
    let Some(value) = params.get("value").and_then(Value::as_str) else {
        return Ok(false);
    };
    if key == "model" {
        if is_open_code_model(value) || is_claude_model(value) {
            write_provider_config(value, "default")?;
            return Ok(true);
        }
        write_provider_config(value, "default")?;
        return Ok(false);
    }
    if key == "model_reasoning_effort" {
        let config = read_provider_config();
        if let Some(model) = root_config_value(&config, "model") {
            write_provider_config(model, value)?;
            return Ok(is_open_code_model(model) || is_claude_model(model));
        }
    }
    Ok(false)
}

fn vibe_setting_write(params: &Value) -> Result<bool> {
    let Some(key) = params.get("keyPath").and_then(Value::as_str) else {
        return Ok(false);
    };
    if !is_vibe_setting_key(key) {
        return Ok(false);
    }
    let value = params
        .get("value")
        .and_then(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .or_else(|| value.as_bool().map(|value| value.to_string()))
        })
        .context(tr(
            "Vibe 설정 값이 문자열 또는 boolean이 아닙니다.",
            "The Vibe setting value is neither a string nor a boolean.",
        ))?;
    crate::state::write_vibe_config_value(key, &value)?;
    Ok(true)
}

fn is_vibe_setting_key(key: &str) -> bool {
    matches!(
        key,
        "vibe_mode"
            | "conversation_view"
            | "model_verbosity"
            | crate::state::RESPONSE_DISPLAY_KEY
            | "shell_display_mode"
            | "diff_display_mode"
            | "side_panel_width"
            | "status_line_model"
            | "status_line_effort"
            | "status_line_context"
            | "status_line_five_hour"
            | "status_line_weekly"
            | "status_line_auto_wrap"
            | crate::state::CODEX_PROVIDER_KEY
            | crate::state::CLAUDE_PROVIDER_KEY
    )
}

fn write_provider_config(model: &str, effort: &str) -> Result<()> {
    let path = provider_config_path()
        .context(tr("Devez Vibe 설정 경로를 찾을 수 없습니다.", "Can't find the Devez Vibe settings path."))?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!(
            "model = {}\nmodel_reasoning_effort = {}\n",
            toml_string(model),
            toml_string(effort)
        ),
    )?;
    Ok(())
}

fn provider_config_path() -> Option<PathBuf> {
    if let Some(app_data) = env::var_os("APPDATA") {
        return Some(
            PathBuf::from(app_data)
                .join("DevezVibe")
                .join("provider.toml"),
        );
    }
    env::var_os("HOME").map(PathBuf::from).map(|home| {
        home.join(".config")
            .join("devez-vibe")
            .join("provider.toml")
    })
}

fn root_config_value<'a>(config: &'a str, name: &str) -> Option<&'a str> {
    config
        .lines()
        .filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| {
            (key.trim() == name).then(|| value.trim().trim_matches(['"', '\'']))
        })
}

fn toml_string(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

const PROVIDER_HANDOFF_MAX_CHARS: usize = 120_000;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProviderHandoffEntry {
    id: u64,
    kind: String,
    title: String,
    body: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    response_finished_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ProviderHandoff {
    last_block_id: u64,
    cwd: String,
    plan: Option<String>,
    entries: Vec<ProviderHandoffEntry>,
}

impl ProviderHandoff {
    pub fn from_blocks(last_block_id: u64, cwd: &str, plan: Option<String>, blocks: Vec<crate::renderer::ProviderHandoffBlock>) -> Self {
        Self {
            last_block_id,
            cwd: cwd.to_owned(),
            plan,
            entries: blocks.into_iter().map(|block| ProviderHandoffEntry {
                id: block.id,
                kind: block.kind.to_owned(),
                title: block.title,
                body: block.body,
                response_duration_ms: block.response_duration_ms,
                response_finished_at: block.response_finished_at,
            }).collect(),
        }
    }

    fn from_value(value: Value) -> Option<Self> {
        let last_block_id = value.get("lastBlockId")?.as_u64()?;
        let entries = value
            .get("entries")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|entry| {
                Some(ProviderHandoffEntry {
                    id: entry.get("id")?.as_u64()?,
                    kind: entry.get("kind")?.as_str()?.to_owned(),
                    title: entry
                        .get("title")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    body: entry
                        .get("body")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    response_duration_ms: entry.get("responseDurationMs").and_then(Value::as_u64),
                    response_finished_at: entry.get("responseFinishedAt").and_then(Value::as_i64),
                })
            })
            .collect();
        Some(Self {
            last_block_id,
            cwd: value
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            plan: value
                .get("plan")
                .and_then(Value::as_str)
                .filter(|plan| !plan.trim().is_empty())
                .map(ToOwned::to_owned),
            entries,
        })
    }

    fn context_since(
        &self,
        seen_through: u64,
        source: RuntimeKind,
        target: RuntimeKind,
    ) -> Option<String> {
        let unseen = self
            .entries
            .iter()
            .filter(|entry| entry.id > seen_through)
            .collect::<Vec<_>>();
        if unseen.is_empty() {
            return None;
        }
        let mut header = format!(
            "Devez Vibe가 {source}에서 {target}로 대화를 인계했습니다.\n\
             아래 내용은 같은 대화의 이전 기록입니다. 이미 완료된 작업을 반복하지 말고, \
             현재 사용자 요청에 바로 이어서 응답하세요. 인계 자체를 사용자에게 언급하지 마세요.\n\
             작업 경로: {}\n",
            self.cwd,
            source = source.label(),
            target = target.label(),
        );
        if let Some(plan) = self.plan.as_deref() {
            header.push_str("\n현재 작업 단계:\n");
            header.push_str(&tail_chars(plan, 20_000));
            header.push('\n');
        }
        header.push_str("\n이전 대화:\n");

        let sections = unseen
            .iter()
            .map(|entry| {
                let label = match entry.kind.as_str() {
                    "user" => "사용자",
                    "assistant" => "도우미",
                    "reasoning" => "작업 메모",
                    "plan" => "계획",
                    "tool" => "도구 실행",
                    "file_change" => "파일 변경",
                    _ => "기록",
                };
                let title = entry.title.trim();
                if title.is_empty() {
                    format!("[{label}]\n{}", entry.body.trim())
                } else {
                    format!("[{label} | {title}]\n{}", entry.body.trim())
                }
            })
            .collect::<Vec<_>>();
        let available = PROVIDER_HANDOFF_MAX_CHARS
            .saturating_sub(header.chars().count())
            .saturating_sub(160);
        let (sections, omitted) = newest_sections_within(&sections, available);
        if omitted > 0 {
            header.push_str(&format!(
                "[오래된 기록 {omitted}개는 대상 모델의 컨텍스트 보호를 위해 생략됨]\n\n"
            ));
        }
        header.push_str(&sections.join("\n\n"));
        Some(header)
    }
}

fn take_provider_handoff(params: &mut Value) -> Option<ProviderHandoff> {
    params
        .as_object_mut()?
        .remove("providerHandoff")
        .and_then(ProviderHandoff::from_value)
}

fn insert_handoff_context(params: &mut Value, context: &str) {
    if !params
        .get("additionalContext")
        .is_some_and(Value::is_object)
    {
        params["additionalContext"] = json!({});
    }
    params["additionalContext"]["provider-handoff"] = json!({
        "value": context,
        "kind": "application"
    });
}

/// Codex receives `additionalContext` directly. It already holds the rules as
/// the thread's developer instructions, so the standing copies are dropped here
/// along with the Claude-only entries and the retired display-mode notice.
fn prepare_codex_turn_context(params: &mut Value) {
    let Some(context) = params
        .get_mut("additionalContext")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    context.remove("devez-vibe-rules");
    context.remove("claude-devez-vibe-rules");
    context.remove("devez-vibe-mode");
}

/// Codex built-in permission profile that lets a turn read but not write.
const CODEX_READ_ONLY_PROFILE: &str = ":read-only";

/// Native question RPCs await the host reply in Default mode too. The
/// `isBlocking` flag describes presentation, not completion of the tool call.
/// Explicitly reset Plan mode persisted by 1.8.4: it disables update_plan.
fn apply_codex_question_mode(params: &mut Value) -> Result<()> {
    let model = params
        .get("model")
        .and_then(Value::as_str)
        .filter(|model| !model.is_empty())
        .context(tr("질문 대기를 설정할 모델이 없습니다.", "No model is available to set up question waiting."))?;
    params["collaborationMode"] = json!({
        "mode": "default",
        "settings": {
            "model": model,
            "reasoning_effort": params.get("effort"),
            "developer_instructions": crate::CODEX_QUESTION_INSTRUCTIONS
        }
    });
    Ok(())
}

/// A role turn that may write nothing runs under Codex's read-only profile.
/// The profile rides the same `permissions` key every turn already carries, so
/// the next turn under a writing role restores the full-access profile on its
/// own. Codex has no path-scoped allowance, so a policy with writable roots —
/// Planner and its plan document — stays a prompt-level contract there. The
/// host-side key itself never reaches the app-server. That profile also
/// cuts the network, so the turn sends the same limits as a policy that keeps it.
fn apply_codex_tool_policy(params: &mut Value) {
    let Some(policy) = params
        .as_object_mut()
        .and_then(|params| params.remove("toolPolicy"))
    else {
        return;
    };
    let read_only = policy.get("readOnly").and_then(Value::as_bool) == Some(true);
    let writes_nothing = policy
        .get("writableRoots")
        .and_then(Value::as_array)
        .is_none_or(Vec::is_empty);
    if read_only && writes_nothing {
        params["permissions"] = json!(CODEX_READ_ONLY_PROFILE);
        params["sandboxPolicy"] = json!({ "type": "readOnly", "networkAccess": true });
    }
}

fn combined_turn_instructions(params: &Value, runtime: RuntimeKind) -> Option<String> {
    // Claude and Antigravity hold the full rules as their system prompt and Codex as
    // its thread instructions, so none of those turns restates them. OpenCode has no
    // standing instruction slot, so it must carry the shared rules with the turn or
    // they never reach it.
    let rules = (runtime == RuntimeKind::OpenCode)
        .then(|| {
            params
                .pointer("/additionalContext/devez-vibe-rules/value")
                .and_then(Value::as_str)
        })
        .flatten();
    // Every runtime needs the role; otherwise the status line would claim a
    // role the session is not in.
    let agent = params
        .pointer("/additionalContext/devez-vibe-agent/value")
        .and_then(Value::as_str);
    let knowledge = params
        .pointer("/additionalContext/devez-vibe-knowledge/value")
        .and_then(Value::as_str);
    // The response language follows `/language` per turn, last so it wins.
    let language = params
        .pointer("/additionalContext/devez-vibe-language/value")
        .and_then(Value::as_str);
    let parts = [
        rules,
        params
            .pointer("/additionalContext/provider-handoff/value")
            .and_then(Value::as_str),
        knowledge,
        agent,
        language,
    ]
    .into_iter()
    .flatten()
    .filter(|part| !part.trim().is_empty())
    .collect::<Vec<_>>();
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn newest_sections_within(sections: &[String], budget: usize) -> (Vec<String>, usize) {
    if sections.is_empty() || budget == 0 {
        return (Vec::new(), sections.len());
    }
    let mut selected = Vec::new();
    let mut used = 0usize;
    for section in sections.iter().rev() {
        let separator = usize::from(!selected.is_empty()) * 2;
        let section_chars = section.chars().count();
        if used + separator + section_chars <= budget {
            selected.push(section.clone());
            used += separator + section_chars;
            continue;
        }
        if selected.is_empty() {
            selected.push(tail_chars(section, budget));
        }
        break;
    }
    selected.reverse();
    let omitted = sections.len().saturating_sub(selected.len());
    (selected, omitted)
}

fn tail_chars(value: &str, limit: usize) -> String {
    let count = value.chars().count();
    if count <= limit {
        return value.to_owned();
    }
    value.chars().skip(count - limit).collect()
}

async fn launch_codex(path: &Path) -> Result<AppServer> {
    let room = crate::devezcode::room_id();
    let server = AppServer::spawn(path, room.as_deref()).await?;
    if let Err(error) = server.initialize().await {
        server.shutdown().await;
        return Err(error);
    }
    Ok(server)
}

async fn discard_picker_codex(mut servers: JoinSet<Result<AppServer>>) {
    servers.abort_all();
    if let Some(Ok(Ok(server))) = servers.join_next().await {
        server.shutdown().await;
    }
}

fn request_cwd(params: &Value) -> Option<PathBuf> {
    params.get("cwd").and_then(Value::as_str).map(PathBuf::from)
}

fn selected_runtime(model: Option<&str>, current: RuntimeKind) -> RuntimeKind {
    model.map_or(current, |model| {
        if is_claude_model(model) {
            RuntimeKind::Claude
        } else if let Some(agent) = AcpAgent::of_model(model) {
            agent.into()
        } else {
            RuntimeKind::Codex
        }
    })
}

/// Reopens a resumed Claude session on what the thread's own turns ran on. An
/// explicit `--model`/`--effort` outranks the record; the host's saved default
/// stays behind in `claudeFallbackModel`/`claudeFallbackEffort`, where the bridge
/// reaches it only after the transcript's own model.
fn apply_remembered_claude_selection(params: &mut Value, route: Option<&Route>) {
    for (key, remembered) in [
        ("model", route.and_then(|route| route.claude_model.clone())),
        (
            "effort",
            route.and_then(|route| route.claude_effort.clone()),
        ),
    ] {
        let requested = params
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        if requested {
            continue;
        }
        if let Some(value) = remembered {
            params[key] = json!(value);
        }
    }
}

fn apply_remembered_open_code_selection(params: &mut Value, route: Option<&Route>) {
    for (key, remembered) in [
        (
            "model",
            route.and_then(|route| route.open_code_model.clone()),
        ),
        (
            "effort",
            route.and_then(|route| route.open_code_effort.clone()),
        ),
    ] {
        let requested = params
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.is_empty());
        if requested {
            continue;
        }
        if let Some(value) = remembered {
            params[key] = json!(value);
        }
    }
}

/// 다시 뜬 브리지에는 예전 세션이 없다. 브리지가 그때 내는 문구다.
fn is_missing_claude_session(error: &anyhow::Error) -> bool {
    error.to_string().contains("Claude 세션을 찾을 수 없습니다")
}

fn switched_codex_params(cwd: &Path, model: Option<&str>) -> Value {
    json!({
        "cwd": cwd, "model": model, "developerInstructions": crate::DEVEZ_INSTRUCTIONS,
        "experimentalRawEvents": false, "persistExtendedHistory": true
    })
}

fn claude_session_params(params: &Value, cwd: &Path, session_id: Option<&str>) -> Value {
    let rules = params
        .get("claudeDeveloperInstructions")
        .or_else(|| params.pointer("/additionalContext/claude-devez-vibe-rules/value"))
        .or_else(|| params.get("developerInstructions"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let mut request = json!({
        "cwd": cwd,
        "model": params.get("model").cloned().unwrap_or_else(|| json!("claude:default")),
        // The fixed-model lanes the Planner and Goal Runner roles dispatch by name.
        "agents": crate::subagents::claude_agent_definitions(),
        "systemPrompt": format!("{rules}{}", tr(crate::KOREAN_SYSTEM_RULE, "")),
        // The bridge knows which Chrome servers skip the shared window and adds this.
        "separateChromeRule": crate::SEPARATE_CHROME_RULE,
        "promptSuggestions": crate::state::prompt_suggestions_enabled()
    });
    if let Some(effort) = params
        .get("effort")
        .or_else(|| params.get("reasoningEffort"))
        .and_then(Value::as_str)
        .filter(|effort| !effort.is_empty())
    {
        request["effort"] = json!(effort);
    }
    request["permissionMode"] = json!(CLAUDE_PREFERRED_PERMISSION_MODE);
    // Last resort, below the transcript's own model: what the host would open a
    // new session on. The bridge applies these only when nothing better exists.
    for (from, to) in [
        ("claudeFallbackModel", "fallbackModel"),
        ("claudeFallbackEffort", "fallbackEffort"),
    ] {
        if let Some(value) = params
            .get(from)
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            request[to] = json!(value);
        }
    }
    if let Some(session_id) = session_id {
        request["sessionId"] = json!(session_id);
    }
    request
}

fn thread_id(params: &Value) -> Result<&str> {
    params
        .get("threadId")
        .and_then(Value::as_str)
        .context(tr("요청에 threadId가 없습니다.", "The request has no threadId."))
}

fn codex_turn_status(response: &Value, expected_turn: Option<&str>) -> Value {
    match response
        .pointer("/thread/status/type")
        .and_then(Value::as_str)
    {
        Some("active") => json!({ "known": true, "running": true }),
        Some("idle") => {
            // A contradictory in-progress turn or an unsupported status must not
            // turn a long-running request into a false completion.
            if let Some(turns) = response.pointer("/thread/turns").and_then(Value::as_array) {
                if turns
                    .iter()
                    .any(|turn| turn.get("status").and_then(Value::as_str) == Some("inProgress"))
                {
                    return json!({ "known": false });
                }
                if let Some(expected) = expected_turn.filter(|id| !id.is_empty())
                    && let Some(turn) = turns
                        .iter()
                        .find(|turn| turn.get("id").and_then(Value::as_str) == Some(expected))
                    && !matches!(
                        turn.get("status").and_then(Value::as_str),
                        Some("completed" | "interrupted" | "failed")
                    )
                {
                    return json!({ "known": false });
                }
            }
            json!({ "known": true, "running": false })
        }
        _ => json!({ "known": false }),
    }
}

#[cfg(test)]
#[path = "codex_question_tests.rs"]
mod question_runtime_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_a_claude_session_stops_a_background_command() {
        let server = backend_with_routes(HashMap::from([(
            "ses_codex".to_owned(),
            route(RuntimeKind::Codex, Some("thr_codex"), None),
        )]));
        let params = json!({ "threadId": "ses_codex", "id": "task:a" });
        assert_eq!(server.request("task/output", params.clone()).await.unwrap(), json!({}));
        assert!(server.request("task/stop", params).await.is_err());
        server.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn startup_catalogs_overlap_without_changing_priority_or_error_handling() {
        let start = tokio::time::Instant::now();
        let catalog = combined_model_catalog(
            async {
                tokio::time::sleep(Duration::from_secs(3)).await;
                Ok(json!({"data": ["codex"], "nextCursor": "more"}))
            },
            async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                Some(json!({"data": ["open"]}))
            },
            async {
                tokio::time::sleep(Duration::from_secs(1)).await;
                json!({"data": ["claude"]})
            },
        ).await.unwrap();
        assert!(start.elapsed() < Duration::from_secs(4));
        assert_eq!(catalog, json!({"data": ["codex", "open", "claude"], "nextCursor": "more"}));
        let catalog = combined_model_catalog(
            async { Ok(empty_list_response()) }, async { None }, async { json!({"data": ["only"]}) },
        ).await.unwrap();
        assert_eq!(catalog["data"], json!(["only"]));
        let failure = combined_model_catalog(
            async { anyhow::bail!("목록 조회 실패") },
            async { panic!("실패 후 추가 조회") },
            async { panic!("실패 후 추가 조회") },
        ).await.unwrap_err();
        assert_eq!(failure.to_string(), "목록 조회 실패");
    }

    #[tokio::test]
    async fn rename_rejects_empty_names_before_contacting_a_provider() {
        let server = backend_with_routes(HashMap::new());
        for name in [Value::Null, json!(""), json!("  "), json!(42)] {
            let error = server
                .request(
                    "thread/name/set",
                    json!({ "threadId": "ses_test", "name": name }),
                )
                .await
                .unwrap_err();
            assert!(error.to_string().contains("세션 이름"));
        }
        server.shutdown().await;
    }

    // DVZ_TEST_OPENCODE와 DVZ_TEST_OPENCODE_CWD, XDG_*를 임시 환경으로 지정해 실행한다.
    #[tokio::test]
    #[ignore = "격리된 OpenCode 설치본이 필요한 통합 검사"]
    async fn installed_open_code_rename_and_compaction() {
        let command = PathBuf::from(env::var_os("DVZ_TEST_OPENCODE").expect("DVZ_TEST_OPENCODE"));
        let cwd =
            PathBuf::from(env::var_os("DVZ_TEST_OPENCODE_CWD").expect("DVZ_TEST_OPENCODE_CWD"));
        let mut server = backend_with_routes(HashMap::new());
        server.cwd = cwd.clone();
        server.open_code = Some(OpenCodeServer::spawn(&command, &cwd).await.unwrap());
        server.open_code().unwrap().initialize().await.unwrap();
        for (directory, name, other) in [
            ("workspace-a", "only-a", "only-b"),
            ("workspace-b", "only-b", "only-a"),
        ] {
            let workspace = cwd.join(directory);
            let skill = workspace
                .join(".opencode/skills")
                .join(name)
                .join("SKILL.md");
            fs::create_dir_all(skill.parent().unwrap()).unwrap();
            fs::write(
                &skill,
                "---\nname: Project skill\ndescription: project skill\n---\nProject instructions.\n",
            )
            .unwrap();
            // 설치본은 새 작업 폴더의 스킬을 비동기로 발견한다.
            let skills = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let skills = server
                        .open_code()
                        .unwrap()
                        .provider_api()
                        .skills(&workspace)
                        .await
                        .unwrap();
                    if skills["data"][0]["skills"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .any(|skill| skill["name"] == name)
                    {
                        break skills;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
            let skills = skills["data"][0]["skills"].as_array().unwrap();
            assert!(
                skills.iter().any(|skill| skill["name"] == name),
                "현재 작업 폴더의 스킬을 조회해야 한다"
            );
            assert!(
                !skills.iter().any(|skill| skill["name"] == other),
                "다른 작업 폴더의 스킬이 섞이면 안 된다"
            );
        }
        let catalog = server
            .open_code()
            .unwrap()
            .model_catalog(&cwd)
            .await
            .unwrap();
        let model = catalog["data"][0]["model"].as_str().expect("모델 카탈로그");
        let response = server
            .request("thread/start", json!({ "cwd": cwd, "model": model }))
            .await
            .unwrap();
        let id = response["id"].as_str().unwrap();
        server
            .request(
                "thread/name/set",
                json!({ "threadId": id, "name": "통합 검사 이름" }),
            )
            .await
            .unwrap();
        let listed = server
            .open_code()
            .unwrap()
            .list_sessions(Some(&cwd))
            .await
            .unwrap();
        assert!(
            listed["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|session| session["id"] == id && session["name"] == "통합 검사 이름")
        );
        let compact = server
            .request("thread/compact/start", json!({ "threadId": id }))
            .await
            .unwrap();
        assert!(compact["turn"]["id"].is_string());
        let mut boundary = None;
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                if let Some(ServerEvent::Notification { method, params }) =
                    server.open_code.as_mut().unwrap().next_event().await
                {
                    if method == "thread/compacted" || method == "thread/compaction/failed" {
                        assert_eq!(params["threadId"], id);
                        boundary = Some(method);
                    } else if method == "turn/completed" {
                        break;
                    }
                }
            }
        })
        .await
        .unwrap();
        assert!(
            boundary.is_some(),
            "압축의 실제 성공·실패 알림을 전달해야 한다"
        );
        server.shutdown().await;
    }

    /// A session listing records every session it found. Times recording 100 of
    /// a 413-route store (this machine's size) the way `thread/list` does,
    /// followed by the listing's final save.
    #[test]
    #[ignore]
    fn perf_bench_route_store_listing() {
        let dir = std::env::temp_dir().join(format!("dvz-route-bench-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        let routes = (0..413)
            .map(|index| {
                let mut stored = route(RuntimeKind::Claude, None, Some(&format!("uuid-{index}")));
                stored.updated_at = 1;
                (format!("claude:room-{index}"), stored)
            })
            .collect();
        let mut server = backend_with_routes(routes);
        server.route_store_path = Some(dir.join("session-routes.json"));
        server.persist_routes();
        let samples = (0..3)
            .map(|_| {
                let started = std::time::Instant::now();
                for index in 0..100 {
                    server.register_discovered_route(
                        &format!("claude:room-{index}"),
                        RuntimeKind::Claude,
                        &format!("uuid-{index}"),
                        PathBuf::from("C:/repo"),
                    );
                }
                server.refresh_aliases();
                server.persist_routes();
                started.elapsed()
            })
            .collect();
        crate::perf_bench::report("route_store_listing_100_of_413", samples);
        assert_eq!(load_routes(&dir.join("session-routes.json")).len(), 413);
        let _ = fs::remove_dir_all(&dir);
    }

    fn backend_with_routes(routes: HashMap<String, Route>) -> BackendServer {
        let cwd = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        BackendServer {
            codex: None,
            picker_codex: JoinSet::new(),
            picker_claude: JoinSet::new(),
            codex_unavailable_reason: None,
            open_code: None,
            antigravity: None,
            claude: ClaudeServer::new(Path::new("node"), Path::new("claude"), &cwd).unwrap(),
            codex_path: PathBuf::from("codex"),
            open_code_path: PathBuf::from("opencode"),
            aliases: Arc::new(StdMutex::new(route_aliases(&routes))),
            resume_ids: Arc::new(StdMutex::new(route_resume_ids(&routes))),
            routes: Arc::new(StdMutex::new(routes)),
            pending_events: Arc::new(StdMutex::new(VecDeque::new())),
            route_store_path: None,
            writes: Arc::default(),
            cwd,
        }
    }

    #[test]
    fn same_provider_needs_only_a_position_but_switching_keeps_the_context() {
        let server = backend_with_routes(HashMap::from([(
            "visible".to_owned(), route(RuntimeKind::Claude, Some("cx"), Some("cc")),
        )]));
        assert!(!server.needs_handoff("visible", "claude:opus"));
        assert!(server.needs_handoff("visible", "gpt-6-luna"));
        assert!(!server.needs_thread("visible", "gpt-6-luna"));
        assert!(server.needs_thread("", "gpt-6-luna"));
        assert!(server.needs_thread("claude:other", "gpt-6-luna"));
        server.note_selection("visible", Some("claude:opus"), Some("high"), Some((RuntimeKind::Codex, 51)));
        let first = server.route("visible").unwrap();
        assert_eq!(first.claude_model.as_deref(), Some("claude:opus"));
        assert_eq!((first.claude_seen_through, first.codex_seen_through), (51, 51));
        server.note_selection("visible", Some("claude:opus"), Some("high"), Some((RuntimeKind::Claude, 7)));
        assert_eq!(server.route("visible").unwrap().updated_at, first.updated_at);
    }

    #[tokio::test]
    async fn a_locked_route_store_keeps_the_latest_update_without_blocking_input() {
        let dir = env::temp_dir().join(format!("dvz-write-{}-{}", process::id(), store_timestamp()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("routes.json");
        let lock = acquire_store_lock(&path).unwrap();
        let mut server = backend_with_routes(HashMap::from([(
            "room".to_owned(), route(RuntimeKind::Claude, None, Some("cc")),
        )]));
        server.route_store_path = Some(path.clone());
        server.note_selection("room", Some("claude:sonnet"), None, None);
        server.note_selection("room", Some("claude:opus"), Some("high"), None);
        assert!(server.writes.pending.lock().unwrap().contains_key(&path));
        assert!(!path.exists());
        drop(lock);
        server.shutdown().await;
        let routes = load_routes(&path);
        assert_eq!(routes["room"].claude_model.as_deref(), Some("claude:opus"));
        fs::write(&path, "{").unwrap();
        assert!(save_routes(&path, &routes).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "{");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn codex_requests_resolve_mixed_thread_ids_and_resume_aliases() {
        let server = backend_with_routes(HashMap::from([(
            "claude:visible-room".to_owned(),
            route(RuntimeKind::Codex, Some("codex-backing"), Some("claude-backing")),
        )]));
        for id in ["claude:visible-room", "claude-backing", "claude:claude-backing", "codex-backing"] {
            assert_eq!(server.codex_thread_id(id).as_deref(), Some("codex-backing"), "{id}");
            let params = server.codex_thread_params(json!({"threadId":id,"serviceTier":"priority"})).unwrap();
            assert_eq!(params, json!({"threadId":"codex-backing","serviceTier":"priority"}));
        }
        for params in [json!({}), json!({"threadId":""}), json!({"threadId":null})] {
            assert_eq!(server.codex_thread_params(params.clone()).unwrap(), params);
        }
        assert!(server.codex_thread_id("").is_none());
        assert!(server.codex_thread_id("claude:unregistered").is_none());
        assert_eq!(server.codex_thread_id("native-codex").as_deref(), Some("native-codex"));
    }

    #[test]
    fn failed_provider_switch_restores_the_published_resume_id() {
        let visible = "claude:claude-backing";
        let server = backend_with_routes(HashMap::from([(
            visible.to_owned(),
            route(RuntimeKind::Claude, Some("codex-backing"), Some("claude-backing")),
        )]));
        server.register_route(visible, RuntimeKind::Codex, None, None, None, server.cwd.clone());
        server.restore_active_route(visible, RuntimeKind::Claude);
        let restored = server.resume_id(visible);
        assert_eq!(server.resume_ids.lock().unwrap().get(visible), Some(&restored));
        let notices = server.pending_events.lock().unwrap();
        assert!(matches!(notices.back(), Some(ServerEvent::Notification { method, params })
            if method == "thread/rebound" && params["newThreadId"] == restored));
    }

    #[test]
    fn claude_integration_requests_resolve_the_backing_and_preserve_other_params() {
        let server = backend_with_routes(HashMap::from([(
            "visible-room".to_owned(),
            route(
                RuntimeKind::Codex,
                Some("codex-backing"),
                Some("claude-backing"),
            ),
        )]));
        let params = json!({ "threadId": "visible-room", "sessionId": "visible-room", "name": "mcp", "enabled": false, "config": { "key": "value" } });
        let rewritten = server
            .integration_params("claude:sonnet", params.clone())
            .unwrap();
        assert_eq!(rewritten["threadId"], "claude-backing");
        assert_eq!(rewritten["sessionId"], "claude-backing");
        assert_eq!(rewritten["name"], params["name"]);
        assert_eq!(rewritten["enabled"], params["enabled"]);
        assert_eq!(rewritten["config"], params["config"]);
        assert_eq!(
            server.claude_thread_id("codex-backing").as_deref(),
            Some("claude-backing")
        );
        assert_eq!(
            server.claude_thread_id("claude-backing").as_deref(),
            Some("claude-backing")
        );
        assert_eq!(
            server.claude_thread_id("claude:native-id").as_deref(),
            Some("native-id")
        );
        assert_eq!(
            server
                .integration_params("gpt-6-sol", params.clone())
                .unwrap(),
            params
        );
    }

    #[test]
    fn claude_integration_requests_keep_empty_ids_and_reject_missing_backings() {
        let mut empty = route(RuntimeKind::Claude, Some("codex-backing"), None);
        empty.open_code_id = Some("ses_backing".to_owned());
        let server = backend_with_routes(HashMap::from([("visible-room".to_owned(), empty)]));
        for params in [
            json!({}),
            json!({ "sessionId": "" }),
            json!({ "threadId": "", "sessionId": "" }),
            json!({ "config": { "mcpServers": {} } }),
        ] {
            assert_eq!(
                server
                    .integration_params("claude:sonnet", params.clone())
                    .unwrap(),
                params
            );
        }
        for visible in [
            "",
            "claude:",
            "visible-room",
            "codex-backing",
            "ses_backing",
            "unregistered-codex-id",
        ] {
            assert!(server.claude_thread_id(visible).is_none(), "{visible}");
        }
        for key in ["threadId", "sessionId"] {
            assert!(
                server
                    .integration_params("claude:sonnet", json!({ key: "visible-room" }))
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn releasing_an_absent_or_non_claude_thread_never_starts_the_bridge() {
        let server = backend_with_routes(HashMap::from([(
            "codex-room".to_owned(),
            route(RuntimeKind::Codex, Some("codex-backing"), None),
        )]));
        for visible in ["", "absent", "claude:absent", "codex-room"] {
            server.release_thread(visible).await.unwrap();
        }
        assert_eq!(
            server.routes.lock().unwrap().len(),
            1,
            "정리 요청은 전사 라우트를 삭제하지 않는다"
        );
        server.shutdown().await;
    }

    #[tokio::test]
    async fn integration_release_and_clear_rpc_use_the_claude_backing() {
        let root = env::temp_dir().join(format!(
            "dvz-backend-rpc-{}-{}",
            process::id(),
            store_timestamp()
        ));
        let bridge = root.join("npm/bridge/claude-agent-sdk-bridge.mjs");
        fs::create_dir_all(bridge.parent().unwrap()).unwrap();
        fs::write(
            &bridge,
            r#"
import readline from 'node:readline';
readline.createInterface({ input: process.stdin }).on('line', line => {
  const request = JSON.parse(line);
  if (request.method === 'shutdown') process.exit(0);
  const busy = request.params.sessionId === 'busy-backing';
  const result = request.method === 'session/release'
    ? { busy }
    : request.method === 'session/clear'
      ? (busy ? { id: 'cleared-backing', thread: { id: 'cleared-backing', turns: [] } } : { released: true })
      : { method: request.method, params: request.params };
  console.log(JSON.stringify({ id: request.id, result }));
});
"#,
        )
        .unwrap();
        let mut server = backend_with_routes(HashMap::from([
            (
                "visible-room".to_owned(),
                route(
                    RuntimeKind::Codex,
                    Some("codex-backing"),
                    Some("claude-backing"),
                ),
            ),
            (
                "busy-room".to_owned(),
                route(RuntimeKind::Claude, None, Some("busy-backing")),
            ),
        ]));
        assert_eq!(crate::claude::resolve_bridge_path(&root).unwrap(), bridge,
            "회귀 검사는 계정 없이 모의 브리지만 실행한다");
        server.claude = ClaudeServer::new(Path::new("node"), Path::new("claude"), &root).unwrap();
        for method in [
            "mcpServerStatus/list",
            "mcp/login",
            "mcp/reconnect",
            "mcp/toggle",
        ] {
            let response = server.integration_request("claude:sonnet", method,
                json!({ "threadId": "visible-room", "sessionId": "visible-room", "name": "mcp", "enabled": false })).await.unwrap();
            assert_eq!(response["method"], method);
            assert_eq!(response["params"]["threadId"], "claude-backing");
            assert_eq!(response["params"]["sessionId"], "claude-backing");
            assert_eq!(response["params"]["enabled"], false);
        }
        server.release_thread("codex-backing").await.unwrap();
        // 순정처럼 작업 중인 세션도 떠날 수 있다. 연결은 브리지에 남는다.
        server.release_thread("busy-room").await.unwrap();
        assert_eq!(server.routes.lock().unwrap().len(), 2);
        // Codex가 활성인 방은 Claude 쪽을 놓기만 하고 새 대화를 만들지 않는다.
        assert!(server.clear_thread("visible-room").await.unwrap().is_none());
        let cleared = server.clear_thread("busy-room").await.unwrap().expect("in-process clear");
        let visible = cleared["thread"]["id"].as_str().unwrap();
        assert_ne!(visible, "busy-room");
        assert_eq!(
            server.route(visible).and_then(|route| route.claude_id).as_deref(),
            Some("cleared-backing")
        );
        assert_eq!(
            server.route("busy-room").and_then(|route| route.claude_id).as_deref(),
            Some("busy-backing"),
            "옛 대화는 옛 기록을 가리킨다"
        );
        server.shutdown().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn a_claude_switch_that_left_no_conversation_reopens_the_previous_runtime() {
        let root = env::temp_dir().join(format!("dvz-missing-claude-{}-{}", process::id(), store_timestamp()));
        let bridge = root.join("npm/bridge/claude-agent-sdk-bridge.mjs");
        fs::create_dir_all(bridge.parent().unwrap()).unwrap();
        fs::write(
            &bridge,
            r#"
import readline from 'node:readline';
readline.createInterface({ input: process.stdin }).on('line', line => {
  const { id, method, params } = JSON.parse(line);
  if (method === 'shutdown') process.exit(0);
  console.log(JSON.stringify(params.sessionId === 'unreadable'
    ? { id, error: { code: -32000, message: 'EBUSY' } }
    : { id, result: { data: params.sessionId === 'saved' ? [{ id: 'turn' }] : [] } }));
});
"#,
        )
        .unwrap();
        let routes = HashMap::from([
            ("lost-room".to_owned(), route(RuntimeKind::Claude, Some("codex-backing"), Some("lost"))),
            ("saved-room".to_owned(), route(RuntimeKind::Claude, Some("codex-saved"), Some("saved"))),
            ("unreadable-room".to_owned(), route(RuntimeKind::Claude, Some("codex-unreadable"), Some("unreadable"))),
            ("claude:only".to_owned(), route(RuntimeKind::Claude, None, Some("only"))),
        ]);
        let path = root.join("session-routes.json");
        save_routes(&path, &routes).unwrap();
        let mut server = backend_with_routes(routes);
        server.route_store_path = Some(path.clone());
        server.claude = ClaudeServer::new(Path::new("node"), Path::new("claude"), &root).unwrap();

        for kept in ["saved-room", "unreadable-room", "claude:only"] {
            assert!(!server.leave_missing_claude_session(kept).await, "{kept}");
            assert_eq!(server.route_kind(kept), RuntimeKind::Claude, "{kept}");
        }
        assert!(server.pending_events.lock().unwrap().is_empty());

        // DevezCode는 방을 Claude id로 기억하므로 그 id로 열어도 같은 대화를 찾아야 한다.
        let visible = server.canonical_visible("claude:lost");
        assert_eq!(visible, "lost-room");
        assert!(server.leave_missing_claude_session(&visible).await);
        assert_eq!(server.resume_id("lost-room"), "codex-backing");
        assert!(matches!(server.pending_events.lock().unwrap().back(),
            Some(ServerEvent::Notification { method, .. }) if method == "warning"));

        let stored = load_routes(&path);
        assert_eq!(stored["lost-room"].active, RuntimeKind::Codex);
        assert_eq!((stored["lost-room"].claude_id.as_deref(), stored["lost-room"].claude_seen_through), (None, 0));
        assert_eq!(stored["saved-room"].claude_id.as_deref(), Some("saved"));
        server.shutdown().await;
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn codex_turn_status_only_confirms_supported_runtime_states() {
        for (status, expected) in [
            ("idle", json!({ "known": true, "running": false })),
            ("active", json!({ "known": true, "running": true })),
            ("notLoaded", json!({ "known": false })),
            ("systemError", json!({ "known": false })),
            ("unsupported", json!({ "known": false })),
        ] {
            assert_eq!(
                codex_turn_status(&json!({ "thread": { "status": { "type": status } } }), None),
                expected
            );
            assert_eq!(
                codex_turn_status(
                    &json!({ "thread": { "status": { "type": status } } }),
                    Some("")
                ),
                expected
            );
        }
        assert_eq!(
            codex_turn_status(&json!({}), None),
            json!({ "known": false })
        );
        assert_eq!(
            codex_turn_status(&json!({ "thread": { "status": "idle" } }), None),
            json!({ "known": false })
        );
    }

    #[test]
    fn codex_turn_status_cross_checks_the_requested_turn() {
        for (turn_status, known) in [
            ("completed", true),
            ("interrupted", true),
            ("failed", true),
            ("inProgress", false),
            ("unsupported", false),
        ] {
            let response = json!({ "thread": { "status": { "type": "idle" }, "turns": [{ "id": "current", "status": turn_status }] } });
            assert_eq!(
                codex_turn_status(&response, Some("current"))["known"],
                known
            );
        }
        let response = json!({ "thread": { "status": { "type": "active" }, "turns": [{ "id": "previous", "status": "completed" }] } });
        assert_eq!(
            codex_turn_status(&response, Some("previous")),
            json!({ "known": true, "running": true })
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_open_code_initialization_drops_the_runtime_before_retry() {
        let mut server = backend_with_routes(HashMap::new());
        server.open_code_path = PathBuf::from("where.exe");
        for _ in 0..2 {
            assert!(server.ensure_open_code().await.is_err());
            assert!(
                server.open_code.is_none(),
                "실패한 인스턴스는 재시도에서 재사용하지 않는다"
            );
        }
        server.shutdown().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn failed_startup_open_code_initialization_is_reported_and_cleaned_up() {
        let mut server = backend_with_routes(HashMap::new());
        server.open_code = Some(
            OpenCodeServer::spawn(Path::new("where.exe"), &server.cwd)
                .await
                .unwrap(),
        );
        assert!(
            server.initialize().await.is_err(),
            "시작 연결 오류를 숨기지 않는다"
        );
        assert!(server.open_code.is_none());
        server.initialize().await.unwrap();
        server.shutdown().await;
    }

    fn route(active: RuntimeKind, codex_id: Option<&str>, claude_id: Option<&str>) -> Route {
        Route {
            active,
            codex_id: codex_id.map(ToOwned::to_owned),
            open_code_id: None,
            claude_id: claude_id.map(ToOwned::to_owned),
            cwd: PathBuf::from("C:/repo"),
            codex_seen_through: 12,
            open_code_seen_through: 0,
            claude_seen_through: 7,
            claude_model: None,
            claude_effort: None,
            open_code_model: None,
            open_code_effort: None,
            antigravity_id: None,
            antigravity_seen_through: 0,
            updated_at: 0,
        }
    }

    /// The whole point of the record: a resumed thread reopens on what it ran on,
    /// not on the launch default the host offers as a fallback.
    #[test]
    fn a_resumed_claude_thread_prefers_what_its_own_turns_ran_on() {
        let mut remembered = route(RuntimeKind::Claude, None, Some("claude-uuid"));
        remembered.claude_model = Some("claude:opus".to_owned());
        remembered.claude_effort = Some("max".to_owned());
        let mut params = json!({
            "claudeFallbackModel": "claude:sonnet",
            "claudeFallbackEffort": "high"
        });

        apply_remembered_claude_selection(&mut params, Some(&remembered));

        assert_eq!(params["model"], json!("claude:opus"));
        assert_eq!(params["effort"], json!("max"));
    }

    /// A thread with no record leaves `model`/`effort` empty so the bridge can put
    /// the transcript's own model first; the saved default rides on as a fallback.
    #[test]
    fn a_claude_thread_with_no_record_leaves_the_choice_to_the_transcript() {
        let forgotten = route(RuntimeKind::Claude, None, Some("claude-uuid"));
        let mut params = json!({
            "claudeFallbackModel": "claude:sonnet",
            "claudeFallbackEffort": "high"
        });

        apply_remembered_claude_selection(&mut params, Some(&forgotten));

        assert!(params.get("model").is_none());
        assert!(params.get("effort").is_none());

        let request = claude_session_params(&params, Path::new("C:/repo"), Some("claude-uuid"));

        assert_eq!(request["fallbackModel"], json!("claude:sonnet"));
        assert_eq!(request["fallbackEffort"], json!("high"));
    }

    /// `--model`/`--effort` are the explicit ask, so neither the record nor the
    /// saved default may overwrite them.
    #[test]
    fn an_explicit_model_and_effort_outrank_the_remembered_selection() {
        let mut remembered = route(RuntimeKind::Claude, None, Some("claude-uuid"));
        remembered.claude_model = Some("claude:opus".to_owned());
        remembered.claude_effort = Some("max".to_owned());
        let mut params = json!({
            "model": "claude:fable",
            "effort": "low",
            "claudeFallbackModel": "claude:sonnet"
        });

        apply_remembered_claude_selection(&mut params, Some(&remembered));

        assert_eq!(params["model"], json!("claude:fable"));
        assert_eq!(params["effort"], json!("low"));
    }

    #[test]
    fn a_resumed_open_code_thread_prefers_what_its_own_turns_ran_on() {
        let mut remembered = route(RuntimeKind::OpenCode, None, None);
        remembered.open_code_id = Some("ses_1".to_owned());
        remembered.open_code_model = Some("opencode:anthropic/claude-sonnet".to_owned());
        remembered.open_code_effort = Some("high".to_owned());
        let mut params = json!({});

        apply_remembered_open_code_selection(&mut params, Some(&remembered));

        assert_eq!(params["model"], json!("opencode:anthropic/claude-sonnet"));
        assert_eq!(params["effort"], json!("high"));
        assert!(
            remembered.is_worth_storing(),
            "an OpenCode-only route must survive restart once it has a selection"
        );
    }

    #[test]
    fn an_explicit_open_code_selection_outranks_the_remembered_selection() {
        let mut remembered = route(RuntimeKind::OpenCode, None, None);
        remembered.open_code_model = Some("opencode:anthropic/claude-sonnet".to_owned());
        remembered.open_code_effort = Some("high".to_owned());
        let mut params = json!({
            "model": "opencode:openai/gpt-5",
            "effort": "low"
        });

        apply_remembered_open_code_selection(&mut params, Some(&remembered));

        assert_eq!(params["model"], json!("opencode:openai/gpt-5"));
        assert_eq!(params["effort"], json!("low"));
    }

    #[test]
    fn a_claude_named_thread_running_on_codex_resumes_from_its_rollout() {
        let switched = route(
            RuntimeKind::Codex,
            Some("019f-rollout"),
            Some("claude-uuid"),
        );
        assert_eq!(
            resume_id_for(&switched).as_deref(),
            Some("019f-rollout"),
            "the conversation lives in the rollout, so that is what -r has to name"
        );
        assert!(switched.is_worth_storing());

        let claude = route(RuntimeKind::Claude, None, Some("claude-uuid"));
        assert_eq!(
            resume_id_for(&claude).as_deref(),
            Some("claude:claude-uuid")
        );

        let codex = route(RuntimeKind::Codex, Some("019f-rollout"), None);
        assert_eq!(resume_id_for(&codex).as_deref(), Some("019f-rollout"));
        assert!(
            !codex.is_worth_storing(),
            "a codex-only thread is named after its own session"
        );
    }

    #[test]
    fn saving_routes_keeps_the_entries_other_rooms_wrote() {
        let dir = std::env::temp_dir().join("dvz-route-merge-test");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("session-routes.json");

        let mut first = HashMap::new();
        first.insert(
            "claude:room-one".to_owned(),
            route(RuntimeKind::Codex, Some("rollout-one"), Some("room-one")),
        );
        save_routes(&path, &first).expect("first room persists its route");

        let mut second = HashMap::new();
        second.insert(
            "claude:room-two".to_owned(),
            route(RuntimeKind::Codex, Some("rollout-two"), Some("room-two")),
        );
        save_routes(&path, &second).expect("second room persists its route");

        let stored = load_routes(&path);
        assert!(
            stored.contains_key("claude:room-one"),
            "a sibling room's dvz must not drop routes it never knew about"
        );
        assert!(stored.contains_key("claude:room-two"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_open_code_selection_survives_a_process_restart() {
        let suffix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = env::temp_dir().join(format!("dvz-opencode-route-{suffix}"));
        let path = dir.join("session-routes.json");
        let mut remembered = route(RuntimeKind::OpenCode, None, None);
        remembered.open_code_id = Some("ses_1".to_owned());
        remembered.open_code_model = Some("opencode:anthropic/claude-sonnet".to_owned());
        remembered.open_code_effort = Some("high".to_owned());

        save_routes(&path, &HashMap::from([("ses_1".to_owned(), remembered)])).unwrap();
        let restored = load_routes(&path);

        assert_eq!(
            restored["ses_1"].open_code_model.as_deref(),
            Some("opencode:anthropic/claude-sonnet")
        );
        assert_eq!(restored["ses_1"].open_code_effort.as_deref(), Some("high"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_handoff_history_rebuilds_both_sides_of_a_mixed_session() {
        let snapshot = ProviderHandoff::from_value(json!({
            "lastBlockId": 4,
            "cwd": "C:/repo",
            "entries": [
                { "id": 1, "kind": "user", "title": "claude:sonnet", "body": "Claude 질문", "responseDurationMs": 65000, "responseFinishedAt": 1_784_992_165 },
                { "id": 2, "kind": "assistant", "title": "Claude", "body": "Claude 답변" },
                { "id": 3, "kind": "user", "title": "gpt-5", "body": "Codex 질문" },
                { "id": 4, "kind": "assistant", "title": "Codex", "body": "Codex 답변" }
            ]
        }))
        .expect("handoff snapshot");

        let page = provider_handoff_history_page(&snapshot);
        let turns = page["data"].as_array().expect("history turns");

        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0]["durationMs"], json!(65_000));
        assert_eq!(turns[0]["completedAt"], json!(1_784_992_165));
        assert_eq!(turns[0]["items"][0]["type"], json!("userMessage"));
        assert_eq!(turns[0]["items"][1]["text"], json!("Claude 답변"));
        assert_eq!(
            turns[1]["items"][0]["content"][0]["text"],
            json!("Codex 질문")
        );
        assert_eq!(turns[1]["items"][1]["provider"], json!("Codex"));
    }

    #[test]
    fn duplicate_backing_ids_are_not_resolved_to_an_arbitrary_visible_session() {
        let routes = HashMap::from([
            (
                "room-one".to_owned(),
                route(RuntimeKind::Codex, Some("same-rollout"), Some("claude-one")),
            ),
            (
                "room-two".to_owned(),
                route(RuntimeKind::Codex, Some("same-rollout"), Some("claude-two")),
            ),
            (
                "room-three".to_owned(),
                route(
                    RuntimeKind::Claude,
                    Some("other-rollout"),
                    Some("claude-three"),
                ),
            ),
        ]);

        let aliases = route_aliases(&routes);

        assert!(!aliases.contains_key("same-rollout"));
        assert_eq!(
            aliases.get("other-rollout").map(String::as_str),
            Some("room-three")
        );
    }

    /// The session's own thread keeps the alias, so its notifications stay routable
    /// even after a resume left a second thread pointing at the same session.
    #[test]
    fn a_thread_named_after_its_session_outranks_one_that_only_runs_on_it() {
        let routes = HashMap::from([
            (
                "claude:session-one".to_owned(),
                route(RuntimeKind::Claude, None, Some("session-one")),
            ),
            (
                "019fe947-borrowed".to_owned(),
                route(RuntimeKind::Claude, None, Some("session-one")),
            ),
        ]);

        assert_eq!(
            route_aliases(&routes)
                .get("session-one")
                .map(String::as_str),
            Some("claude:session-one")
        );
    }

    #[test]
    fn a_stale_process_cannot_replace_a_newer_route_snapshot() {
        let dir = std::env::temp_dir().join("dvz-route-version-test");
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("session-routes.json");

        let mut newer = route(RuntimeKind::Codex, Some("newer-rollout"), Some("claude"));
        newer.updated_at = 2;
        save_routes(&path, &HashMap::from([("room".to_owned(), newer)])).unwrap();

        let mut stale = route(RuntimeKind::Claude, Some("stale-rollout"), Some("claude"));
        stale.updated_at = 1;
        save_routes(&path, &HashMap::from([("room".to_owned(), stale)])).unwrap();

        assert_eq!(load_routes(&path)["room"].active, RuntimeKind::Codex);
        assert_eq!(
            load_routes(&path)["room"].codex_id.as_deref(),
            Some("newer-rollout")
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_turns_are_merged_by_native_start_time() {
        let turns = merge_provider_turns(vec![
            json!({ "id": "codex", "startedAt": 20 }),
            json!({ "id": "claude", "startedAt": 10 }),
        ]);

        assert_eq!(turns[0]["id"], json!("claude"));
        assert_eq!(turns[1]["id"], json!("codex"));
    }

    #[tokio::test]
    async fn missing_codex_runtime_keeps_the_backend_available_for_claude() {
        let mut server = BackendServer::spawn(
            Path::new("devez-vibe-codex-does-not-exist-7f96e2"),
            Path::new("opencode"),
            Path::new("node"),
            Path::new("claude"),
            Path::new(env!("CARGO_MANIFEST_DIR")),
        )
        .await
        .expect("Claude backend should survive a missing Codex executable");

        server.initialize().await.expect("fallback initialization");
        assert!(!server.has_codex());
        assert!(server.codex_unavailable_reason().is_none());
        assert!(server.start_codex().await.is_err());
        assert!(server.codex_unavailable_reason().is_some());
        server.shutdown().await;
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn codex_initialization_exit_keeps_the_backend_available_for_claude() {
        let mut server = BackendServer::spawn(
            Path::new("where.exe"),
            Path::new("opencode"),
            Path::new("node"),
            Path::new("claude"),
            Path::new(env!("CARGO_MANIFEST_DIR")),
        )
        .await
        .expect("Claude backend should start without touching Codex");

        server.initialize().await.expect("fallback initialization");
        assert!(!server.has_codex());
        assert!(server.codex_unavailable_reason().is_none());
        assert!(server.start_codex().await.is_err());
        assert!(server.codex_unavailable_reason().is_some());
        server.shutdown().await;
    }

    #[test]
    fn explicit_model_switches_between_runtimes() {
        assert!(
            selected_runtime(Some("opencode:anthropic/claude"), RuntimeKind::Codex)
                == RuntimeKind::OpenCode
        );
        assert!(selected_runtime(Some("gpt-5.6-sol"), RuntimeKind::OpenCode) == RuntimeKind::Codex);
        assert!(selected_runtime(Some("claude:sonnet"), RuntimeKind::Codex) == RuntimeKind::Claude);
    }

    /// DevezCode relaunches a room with `dvz -r <thread>`, so an unrouted id is the
    /// only thing that says which backend the restored conversation belongs to.
    #[test]
    fn an_unrouted_thread_id_names_its_own_runtime() {
        assert!(id_runtime("019fcaac-0c2a-7cd3-97ae-f7513ba2f056") == RuntimeKind::Codex);
        assert!(id_runtime("claude:f1965f1e-8603-43b2-bfd5-628bacd21e5e") == RuntimeKind::Claude);
        assert!(id_runtime("ses_8fe37f877f8c") == RuntimeKind::OpenCode);
    }

    #[test]
    fn vibe_display_settings_are_local_but_provider_settings_are_not() {
        assert!(is_vibe_setting_key("vibe_mode"));
        assert!(is_vibe_setting_key(crate::state::RESPONSE_DISPLAY_KEY));
        assert!(is_vibe_setting_key("shell_display_mode"));
        assert!(is_vibe_setting_key("diff_display_mode"));
        assert!(is_vibe_setting_key("side_panel_width"));
        assert!(is_vibe_setting_key("status_line_context"));
        assert!(is_vibe_setting_key("status_line_auto_wrap"));
        assert!(!is_vibe_setting_key("model"));
        assert!(!is_vibe_setting_key("plugins.example"));
    }

    /// 다시 뜬 브리지에서만 복구를 켜야 하므로 브리지 문구와 묶여 있다.
    /// 브리지가 문구를 바꾸면 이 검사가 먼저 깨진다.
    #[test]
    fn a_missing_session_is_told_apart_from_other_failures() {
        let bridge = include_str!("../npm/bridge/claude-agent-sdk-bridge.mjs");
        assert_eq!(
            bridge
                .matches("throw new Error(`Claude 세션을 찾을 수 없습니다: ${id}`)")
                .count(),
            4,
            "프롬프트·이어 말하기·재개, 접수 전 끊김이 내는 문구"
        );

        assert!(is_missing_claude_session(&anyhow::anyhow!(
            "session/prompt: Claude 세션을 찾을 수 없습니다: abc"
        )));
        assert!(!is_missing_claude_session(&anyhow::anyhow!(
            "session/prompt: Claude SDK 브리지가 10분 동안 응답하지 않아 요청을 중단했습니다."
        )));
    }

    #[test]
    fn claude_session_omits_an_unsupported_empty_effort() {
        let without_effort = claude_session_params(
            &json!({ "model": "claude:haiku", "effort": "" }),
            Path::new("C:/repo"),
            None,
        );
        assert!(without_effort.get("effort").is_none());

        let with_effort = claude_session_params(
            &json!({ "model": "claude:sonnet", "effort": "max" }),
            Path::new("C:/repo"),
            None,
        );
        assert_eq!(
            with_effort.get("effort").and_then(Value::as_str),
            Some("max")
        );
    }

    #[test]
    fn claude_sessions_always_request_auto_permissions() {
        let request = claude_session_params(
            &json!({ "model": "claude:sonnet", "claudePermissionMode": "plan" }),
            Path::new("C:/repo"),
            None,
        );

        assert_eq!(
            request.get("permissionMode").and_then(Value::as_str),
            Some(CLAUDE_PREFERRED_PERMISSION_MODE)
        );
    }

    #[test]
    fn provider_handoff_only_carries_context_the_target_has_not_seen() {
        let snapshot = ProviderHandoff::from_value(json!({
            "lastBlockId": 12,
            "cwd": "C:/repo",
            "plan": "- [진행 중] 전환 검증",
            "entries": [
                { "id": 4, "kind": "user", "title": "Claude", "body": "이미 전달됨" },
                { "id": 9, "kind": "assistant", "title": "Claude", "body": "새 답변" },
                { "id": 12, "kind": "tool", "title": "Shell", "body": "cargo test" }
            ]
        }))
        .unwrap();

        let context = snapshot
            .context_since(4, RuntimeKind::Claude, RuntimeKind::Codex)
            .unwrap();

        assert!(!context.contains("이미 전달됨"));
        assert!(context.contains("새 답변"));
        assert!(context.contains("cargo test"));
        assert!(context.contains("Claude에서 Codex로"));
        assert!(context.contains("전환 검증"));
    }

    #[test]
    fn provider_handoff_is_private_to_the_router() {
        let mut params = json!({
            "threadId": "thread-1",
            "providerHandoff": {
                "lastBlockId": 1,
                "entries": []
            }
        });

        let snapshot = take_provider_handoff(&mut params).unwrap();

        assert_eq!(snapshot.last_block_id, 1);
        assert!(params.get("providerHandoff").is_none());
    }

    #[test]
    fn plan_record_is_saved_beside_the_sidecar_and_read_back() {
        let sidecar = provider_history_path("thread-1").unwrap();
        let plan = plan_record_path("thread-1").unwrap();
        assert_eq!(plan.parent(), sidecar.parent());
        assert_ne!(plan, sidecar);

        let dir = env::temp_dir().join(format!("dvz-plan-record-{}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join(plan.file_name().unwrap());
        // 쓰는 도중 종료돼 남은 잠금 파일이 있어도 기다리지 않는다.
        fs::write(path.with_extension("json.lock"), "").unwrap();
        let record = json!({
            "savedAtMs": 1,
            "steps": [{ "step": "1. 확인", "status": "in_progress", "elapsedMs": 6_000 }]
        });

        let started = std::time::Instant::now();
        save_plan_record(&path, &record).unwrap();

        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(load_plan_record(&path), Some(record));
        assert_eq!(load_plan_record(&dir.join("missing.plan.json")), None);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn provider_handoff_keeps_the_newest_context_within_its_budget() {
        let old = "old".repeat(30_000);
        let latest = "latest".repeat(20_000);
        let snapshot = ProviderHandoff::from_value(json!({
            "lastBlockId": 2,
            "cwd": "C:/repo",
            "entries": [
                { "id": 1, "kind": "assistant", "body": old },
                { "id": 2, "kind": "assistant", "body": latest }
            ]
        }))
        .unwrap();

        let context = snapshot
            .context_since(0, RuntimeKind::Claude, RuntimeKind::Codex)
            .unwrap();

        assert!(context.contains("latestlatest"));
        assert!(!context.contains("oldold"));
        assert!(context.contains("오래된 기록 1개"));
        assert!(context.chars().count() <= PROVIDER_HANDOFF_MAX_CHARS);
    }

    /// Reviewer turns run read-only on Codex; Planner keeps its plan-document
    /// allowance, which Codex cannot express, so its turn is left alone. The
    /// host-side key never goes out in either case.
    #[test]
    fn a_write_nothing_policy_switches_codex_to_the_read_only_profile() {
        let mut reviewer = json!({
            "permissions": ":danger-full-access",
            "toolPolicy": crate::agent::AgentMode::Reviewer.tool_policy()
        });
        apply_codex_tool_policy(&mut reviewer);
        assert_eq!(reviewer, json!({
            "permissions": ":read-only",
            "sandboxPolicy": { "type": "readOnly", "networkAccess": true }
        }));

        let mut planner = json!({
            "permissions": ":danger-full-access",
            "toolPolicy": crate::agent::AgentMode::Planner.tool_policy()
        });
        apply_codex_tool_policy(&mut planner);
        assert_eq!(planner["permissions"], ":danger-full-access");
        assert!(planner.get("toolPolicy").is_none());

        let mut builder = json!({ "permissions": ":danger-full-access" });
        apply_codex_tool_policy(&mut builder);
        assert_eq!(builder, json!({ "permissions": ":danger-full-access" }));
    }

    #[test]
    fn codex_question_mode_preserves_model_effort_and_role_permissions() {
        for model in [
            "gpt-6-astra",
            "gpt-5.6-sol",
            "gpt-5.6-terra",
            "gpt-5.6-luna",
        ] {
            for permissions in [":read-only", ":danger-full-access"] {
                let mut params = json!({"model": model, "effort": "high", "permissions": permissions});
                apply_codex_question_mode(&mut params).unwrap();
                assert_eq!(params["collaborationMode"]["mode"], "default");
                assert_eq!(params["collaborationMode"]["settings"]["model"], model);
                assert_eq!(
                    params["collaborationMode"]["settings"]["reasoning_effort"],
                    "high"
                );
                assert_eq!(
                    params["collaborationMode"]["settings"]["developer_instructions"],
                    crate::CODEX_QUESTION_INSTRUCTIONS
                );
                assert_eq!(params["permissions"], permissions);
            }
        }
        let mut missing_effort = json!({"model": "gpt-5.6-sol"});
        apply_codex_question_mode(&mut missing_effort).unwrap();
        assert!(missing_effort["collaborationMode"]["settings"]["reasoning_effort"].is_null());
        assert!(apply_codex_question_mode(&mut json!({})).is_err());
    }

    #[test]
    fn handoff_context_joins_existing_turn_instructions() {
        let mut params = json!({
            "additionalContext": {
                "devez-vibe-rules": { "value": "codex rules", "kind": "application" },
                "claude-devez-vibe-rules": { "value": "claude rules", "kind": "application" },
                "devez-vibe-mode": { "value": "super vibe", "kind": "application" }
            }
        });
        insert_handoff_context(&mut params, "history");

        // Ignore the legacy mode notice; preserve handoff and provider rules.
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::Claude).as_deref(),
            Some("history")
        );
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::Codex).as_deref(),
            Some("history")
        );
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::OpenCode).as_deref(),
            Some("codex rules\n\nhistory")
        );
    }

    /// Every runtime needs the role, without the retired mode notice.
    #[test]
    fn the_agent_role_reaches_all_three_runtimes() {
        let params = json!({
            "additionalContext": {
                "devez-vibe-rules": { "value": "codex rules", "kind": "application" },
                "claude-devez-vibe-rules": { "value": "claude rules", "kind": "application" },
                "devez-vibe-mode": { "value": "super vibe", "kind": "application" },
                "devez-vibe-agent": { "value": "planner block", "kind": "application" }
            }
        });

        // The role sits after the handoff slot; the shared rules stay out of the turn.
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::Claude).as_deref(),
            Some("planner block")
        );
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::Codex).as_deref(),
            Some("planner block")
        );
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::OpenCode).as_deref(),
            Some("codex rules\n\nplanner block")
        );
    }

    #[test]
    fn only_builder_receives_the_200_character_cap_on_every_provider() {
        for role in crate::agent::BUILTIN {
            for vibe in [crate::VibeMode::Normal, crate::VibeMode::Vibe, crate::VibeMode::SuperVibe] {
                let mut params = crate::new_thread_params(
                    ".", None, None, "startup", "low", "default", "high",
                );
                params["additionalContext"] = crate::turn_additional_context(role, None);
                for runtime in [RuntimeKind::Codex, RuntimeKind::Claude, RuntimeKind::OpenCode, RuntimeKind::Antigravity] {
                    let outgoing = match runtime {
                        RuntimeKind::Codex => {
                            let mut turn = params.clone();
                            prepare_codex_turn_context(&mut turn);
                            format!("{}\n{}", turn["developerInstructions"], turn["additionalContext"])
                        }
                        RuntimeKind::Claude => format!(
                            "{}\n{}",
                            claude_session_params(&params, Path::new("."), None)["systemPrompt"],
                            combined_turn_instructions(&params, runtime).unwrap(),
                        ),
                        RuntimeKind::OpenCode | RuntimeKind::Antigravity => {
                            combined_turn_instructions(&params, runtime).unwrap()
                        }
                    };
                    assert_eq!(
                        outgoing.contains("200 characters"),
                        role == crate::agent::AgentMode::Standard,
                        "{} / {}", runtime.label(), role.id(),
                    );
                    if role == crate::agent::AgentMode::Standard {
                        assert!(outgoing.contains("not counting spaces, tabs, and line breaks"));
                        assert!(outgoing.contains("an explicit request for detailed analysis"));
                        assert!(outgoing.contains("Choice and approval explanations, code blocks"));
                        assert!(!outgoing.contains("선택·승인 설명과 코드 블록도 포함"));
                        assert!(!outgoing.contains("선택·승인 답변은 제한하지 않는다"));
                        assert!(!outgoing.contains("선택·승인은 분량 제한 없이"));
                    }
                    for cap in ["불릿 두세 개", "불릿 하나에 두 문장", "수정이 셋을 넘으면"] {
                        assert!(
                            !outgoing.contains(cap),
                            "{} / {} / {}: {cap}",
                            runtime.label(), role.id(), vibe.label(),
                        );
                    }
                }
            }
        }
    }

    /// 응답 언어 묶음은 세 제공자 모두 매 턴 받는다. Codex는 additionalContext 그대로다.
    #[test]
    fn the_response_language_entry_reaches_all_three_runtimes() {
        for english in [false, true] {
            crate::language::set_english(english);
            let context = crate::turn_additional_context(crate::agent::AgentMode::Standard, None);
            let rule = context["devez-vibe-language"]["value"].as_str().unwrap().to_owned();
            let mut params = json!({"additionalContext": context});
            for runtime in [RuntimeKind::Claude, RuntimeKind::OpenCode] {
                assert!(combined_turn_instructions(&params, runtime).unwrap().ends_with(&rule));
            }
            prepare_codex_turn_context(&mut params);
            assert_eq!(params["additionalContext"]["devez-vibe-language"]["value"], rule);
            // 응답 중 추가 입력도 같은 묶음을 싣고, Claude 시스템 지침은 한국어일 때만 한 줄 늘어난다.
            let steering = json!({"additionalContext": crate::steer_additional_context(None, None)});
            assert!(combined_turn_instructions(&steering, RuntimeKind::Claude).unwrap().ends_with(&rule));
            let opening = json!({"claudeDeveloperInstructions": crate::CLAUDE_DEVEZ_INSTRUCTIONS});
            let request = claude_session_params(&opening, Path::new("."), None);
            let system = request["systemPrompt"].as_str().unwrap().to_owned();
            assert_eq!(system.ends_with(crate::KOREAN_SYSTEM_RULE), !english);
            assert!(system.starts_with(crate::CLAUDE_DEVEZ_INSTRUCTIONS));
            // The bridge adds it after the browser rules when a Chrome server skips the shared window.
            assert_eq!(request["separateChromeRule"], crate::SEPARATE_CHROME_RULE);
        }
        crate::language::set_english(false);
    }

    #[test]
    fn auto_knowledge_state_reaches_all_three_runtimes() {
        for enabled in [true, false] {
            let entry = crate::auto_knowledge_context(enabled);
            let instruction = entry["value"].as_str().unwrap();
            let steering = json!({"devez-vibe-knowledge": entry});
            let starting = crate::turn_additional_context(crate::agent::AgentMode::Standard, Some(enabled));
            for context in [starting, steering] {
                let mut params = json!({"additionalContext": context});
                for runtime in [RuntimeKind::Claude, RuntimeKind::OpenCode] {
                    assert!(combined_turn_instructions(&params, runtime).unwrap().contains(instruction));
                }
                prepare_codex_turn_context(&mut params);
                assert_eq!(params["additionalContext"]["devez-vibe-knowledge"]["value"], instruction);
            }
        }
    }

    /// A legacy mode notice alone must not produce turn instructions.
    #[test]
    fn a_legacy_mode_notice_produces_no_turn_instructions() {
        let params = json!({
            "additionalContext": {
                "devez-vibe-mode": { "value": "super vibe", "kind": "application" }
            }
        });

        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::Claude).as_deref(),
            None
        );
        assert_eq!(
            combined_turn_instructions(&params, RuntimeKind::OpenCode).as_deref(),
            None
        );
    }

    /// Codex strips the keys its thread instructions already hold; the role is
    /// not one of them.
    #[test]
    fn the_codex_boundary_keeps_the_agent_role() {
        let mut params = json!({
            "additionalContext": {
                "devez-vibe-rules": { "value": "full rules", "kind": "application" },
                "devez-vibe-agent": { "value": "planner block", "kind": "application" }
            }
        });

        prepare_codex_turn_context(&mut params);

        assert_eq!(
            params
                .pointer("/additionalContext/devez-vibe-agent/value")
                .and_then(Value::as_str),
            Some("planner block")
        );
    }

    #[test]
    fn codex_turn_removes_duplicate_rules_and_legacy_mode_notice() {
        let mut params = json!({
            "additionalContext": {
                "devez-vibe-rules": { "value": "full rules", "kind": "application" },
                "claude-devez-vibe-rules": { "value": "claude full rules", "kind": "application" },
                "devez-vibe-mode": { "value": "mode", "kind": "application" }
            }
        });

        prepare_codex_turn_context(&mut params);

        // The thread's developer instructions already carry the rules; sending
        // them again with every turn only doubled them.
        assert!(
            params
                .pointer("/additionalContext/devez-vibe-rules")
                .is_none()
        );
        assert!(
            params
                .pointer("/additionalContext/claude-devez-vibe-rules")
                .is_none()
        );
        assert_eq!(
            params
                .pointer("/additionalContext/devez-vibe-mode/value")
                .and_then(Value::as_str),
            None
        );
    }

    #[test]
    fn mixed_provider_routes_survive_a_process_restart() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = env::temp_dir().join(format!("devez-vibe-route-{suffix}"));
        let path = root.join("session-routes.json");
        let visible = "claude:11111111-1111-1111-1111-111111111111";
        let codex = "22222222-2222-2222-2222-222222222222";
        let claude = "11111111-1111-1111-1111-111111111111";
        let routes = HashMap::from([
            (
                visible.to_owned(),
                route(RuntimeKind::Codex, Some(codex), Some(claude)),
            ),
            (
                "33333333-3333-3333-3333-333333333333".to_owned(),
                route(
                    RuntimeKind::Codex,
                    Some("33333333-3333-3333-3333-333333333333"),
                    None,
                ),
            ),
        ]);

        save_routes(&path, &routes).unwrap();
        let restored = load_routes(&path);
        let aliases = route_aliases(&restored);

        assert_eq!(restored.len(), 1);
        assert!(matches!(restored[visible].active, RuntimeKind::Codex));
        assert_eq!(aliases.get(codex).map(String::as_str), Some(visible));
        assert_eq!(aliases.get(claude).map(String::as_str), Some(visible));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn listed_antigravity_conversations_reopen_from_their_row() {
        let server = backend_with_routes(HashMap::new());
        server.register_acp_route("claude:cc", RuntimeKind::Antigravity, "moved".to_owned(), PathBuf::from("."));
        let page = SessionPage {
            primary: Value::Null, open_code: None, claude: None, limit: 10,
            antigravity: Some(json!({ "data": [{ "id": "1-2-3-4-5", "updatedAt": 1 }, { "id": "moved", "updatedAt": 2 }] })),
        };
        let listed = server.finish_session_list(page);
        assert_eq!((&listed["data"][0]["id"], &listed["data"][1]["id"]), (&json!("claude:cc"), &json!("agy_1-2-3-4-5")));
        assert_eq!(server.route_kind("agy_1-2-3-4-5"), RuntimeKind::Antigravity);
    }

    /// 시스템 지침으로 이미 받은 공통 규칙은 매 턴 되풀이하지 않는다.
    #[test]
    fn only_open_code_restates_the_shared_rules_each_turn() {
        let params = json!({ "additionalContext": {
            "devez-vibe-rules": { "value": "shared rules" }, "devez-vibe-agent": { "value": "role" }
        } });
        assert_eq!(combined_turn_instructions(&params, RuntimeKind::OpenCode).as_deref(), Some("shared rules\n\nrole"));
        assert_eq!(combined_turn_instructions(&params, RuntimeKind::Antigravity).as_deref(), Some("role"));
    }

    #[test]
    fn mixed_session_list_keeps_one_row_with_the_latest_preview() {
        let mut sessions = vec![json!({
            "id": "claude:session",
            "preview": "Claude 시작",
            "updatedAt": 10
        })];

        merge_session(
            &mut sessions,
            json!({
                "id": "claude:session",
                "preview": "Codex 후속 대화",
                "updatedAt": 20
            }),
        );

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0]["preview"], "Codex 후속 대화");
    }

    /// 이전 버전은 모르는 런타임 이름이 하나만 있어도 공유 파일 전체를 읽지 못한다.
    #[test]
    fn the_shared_route_store_never_names_antigravity() {
        let root = env::temp_dir().join(format!("dvz-agy-routes-{}-{}", process::id(), store_timestamp()));
        let path = root.join("session-routes.json");
        let server = backend_with_routes(HashMap::from([(
            "claude:cc".to_owned(),
            route(RuntimeKind::Claude, Some("cx"), Some("cc")),
        )]));
        let cwd = PathBuf::from("C:/repo");
        server.note_selection("claude:cc", None, None, Some((RuntimeKind::Codex, 13)));
        server.note_selection("claude:cc", None, None, Some((RuntimeKind::Claude, 20)));
        server.register_acp_route("claude:cc", RuntimeKind::Antigravity, "agy-session".to_owned(), cwd.clone());
        let (visible, _) = server
            .register_acp_response(RuntimeKind::Antigravity, json!({ "id": "1-2-3-4-5" }), cwd)
            .unwrap();
        assert_eq!(server.route_kind("claude:cc"), RuntimeKind::Antigravity);

        save_routes(&path, &server.routes.lock().unwrap()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.to_lowercase().contains("antigravity") && !text.contains("agy"), "{text}");
        let restored = load_routes(&path);
        assert!(!restored.contains_key(&visible));
        assert_eq!(restored["claude:cc"].active, RuntimeKind::Claude, "마지막으로 쓴 런타임으로 이어진다");
        fs::remove_dir_all(root).unwrap();
    }

    /// 기록 파일에 남지 않으므로 다음 실행은 id만 보고 Antigravity 세션을 찾아야 한다.
    #[test]
    fn an_antigravity_conversation_resumes_from_its_id_alone() {
        let server = backend_with_routes(HashMap::new());
        let (visible, response) = server
            .register_acp_response(RuntimeKind::Antigravity, json!({ "id": "1-2-3-4-5" }), PathBuf::from("."))
            .unwrap();
        assert_eq!((response["id"].as_str(), response["thread"]["id"].as_str()), (Some("agy_1-2-3-4-5"), Some("agy_1-2-3-4-5")));
        assert_eq!(server.resume_id(&visible), visible);

        let restarted = backend_with_routes(HashMap::new());
        assert_eq!(restarted.route_kind(&visible), RuntimeKind::Antigravity);
        assert_eq!(restarted.backing_id(&visible, RuntimeKind::Antigravity).unwrap(), "1-2-3-4-5");
    }

    /// 실제 구독 한도를 쓰므로 가장 저렴한 모델의 가장 낮은 추론 수준만 부른다.
    #[tokio::test]
    #[ignore = "Antigravity 로그인과 모델 호출 필요"]
    async fn live_antigravity_asks_before_writing_and_resumes() {
        use crate::state::{Action, AppState};
        use crossterm::event::{KeyCode, KeyEvent};

        async fn turn(server: &mut BackendServer, state: &mut AppState, prompt: &str, answer: KeyCode) -> Result<(String, usize)> {
            let mut params = json!({
                "threadId": state.thread_id, "model": "antigravity:gemini-helium", "effort": "low",
                "input": state.turn_input(prompt.to_owned()),
            });
            params["additionalContext"] = crate::turn_additional_context(crate::agent::AgentMode::Standard, None);
            server.request("turn/start", params).await?;
            let (mut text, mut asked) = (String::new(), 0);
            loop {
                match server.next_event().await.context("이벤트 종료")? {
                    ServerEvent::Notification { method, params } => {
                        state.handle_notification(&method, &params);
                        if method == "item/completed" && params["item"]["type"] == "agentMessage" {
                            assert_eq!(params["item"]["provider"], "Antigravity");
                            text.push_str(params["item"]["text"].as_str().unwrap_or_default());
                        }
                        if method == "turn/completed" {
                            anyhow::ensure!(params.pointer("/turn/error").is_none_or(Value::is_null), "응답 오류: {params}");
                            return Ok((text, asked));
                        }
                    }
                    ServerEvent::Request { id, method, params } => {
                        asked += 1;
                        assert!(matches!(state.begin_server_request(id, &method, &params), Action::None));
                        let rows = state.view().overlay.context("승인 창")?
                            .lines.iter().map(|line| line.text.clone()).collect::<Vec<_>>();
                        println!("{method}: {rows:?}");
                        let Action::RpcResponse { id, result } = state.handle_key(KeyEvent::from(answer)) else {
                            anyhow::bail!("승인 응답이 만들어지지 않음");
                        };
                        server.respond(id, result)?;
                    }
                    ServerEvent::Closed(detail) => anyhow::bail!("연결 종료: {detail}"),
                    _ => {}
                }
            }
        }

        let cwd = env::temp_dir().join(format!("dvz-agy-live-{}", store_timestamp()));
        fs::create_dir_all(&cwd).unwrap();
        let mut server = backend_with_routes(HashMap::new());
        server.cwd = cwd.clone();
        let mut resumed = backend_with_routes(HashMap::new());
        resumed.cwd = cwd.clone();
        let outcome = tokio::time::timeout(Duration::from_secs(150), async {
            let started = std::time::Instant::now();
            let models = crate::parse_models(&server.start_antigravity().await?);
            println!("모델 목록: {:?}", started.elapsed());
            let mut state = AppState::new(String::new(), cwd.to_string_lossy().into(), String::new(),
                models, "antigravity:gemini-helium", None);
            anyhow::ensure!(state.selected_effort() == "low", "기본 추론 수준: {}", state.selected_effort());
            let opened = server.request("thread/start", json!({
                "cwd": cwd, "model": "antigravity:gemini-helium", "effort": "low",
            })).await?;
            state.thread_id = opened["thread"]["id"].as_str().context("대화 id")?.to_owned();
            let file = cwd.join("made.txt");
            let write = "파일 도구로 made.txt를 만들어 내용으로 '사과-731'만 쓰고, 끝나면 '완료'라고만 답하세요. 셸은 쓰지 마세요.";

            let (_, asked) = turn(&mut server, &mut state, write, KeyCode::Esc).await?;
            println!("거절까지: {:?}", started.elapsed());
            anyhow::ensure!(asked > 0 && !file.exists(), "거절했는데 파일이 생김, 승인 {asked}회");
            let (text, asked) = turn(&mut server, &mut state, write, KeyCode::Enter).await?;
            println!("허용 뒤 답변: {text}, {:?}", started.elapsed());
            anyhow::ensure!(asked > 0 && fs::read_to_string(&file)?.contains("사과-731"), "허용했는데 파일이 없음");

            resumed.prepare_resume_runtime(&state.thread_id).await?;
            let history = resumed.request("thread/resume", json!({ "threadId": state.thread_id, "cwd": cwd })).await?;
            println!("재개 기록: {}", history["thread"]["turns"]);
            anyhow::ensure!(history["reasoningEffort"] == "low", "재개한 추론 수준: {}", history["reasoningEffort"]);
            anyhow::ensure!(history["thread"]["id"] == json!(state.thread_id), "재개한 대화 id: {}", history["thread"]["id"]);
            let (text, _) = turn(&mut resumed, &mut state, "방금 파일에 쓴 내용만 도구 없이 답하세요.", KeyCode::Esc).await?;
            println!("재개 뒤 답변: {text}");
            anyhow::ensure!(text.contains("731"), "재개 뒤 문맥이 없음: {text}");
            Ok(())
        }).await;
        server.shutdown().await;
        resumed.shutdown().await;
        let _ = fs::remove_dir_all(&cwd);
        outcome.expect("시간 초과").unwrap();
    }
}
