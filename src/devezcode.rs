//! Status hand-off to DevezCode, the WPF host that runs this CLI inside a tab.
//!
//! DevezCode launches one CLI per room and passes the room's id down as
//! `DEVEZCODE_ROOM_ID`. Everything it shows around the terminal — the busy
//! spinner, the ❗ waiting badge, the header's last prompt, and which session to
//! resume next time — is read from
//! `%APPDATA%\DevezCode\devezvibe\{sessions,busy,waiting,lastmsg}\<room>.txt`, so
//! this module keeps those four files in step with the session.
//!
//! Outside DevezCode the variable is absent and every function here is a no-op:
//! a plain `dvz` in a plain terminal writes nothing.

use crate::renderer::{AssistantPhase, Block, BlockKind, LiveBlockView};
use crate::state::{AppState, ModelProvider};
use serde_json::{Value, json};
use std::{
    collections::{HashSet, VecDeque},
    env, fs,
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    process,
    sync::{Mutex, OnceLock, PoisonError},
    time::{Duration, Instant},
};

/// The vocabulary DevezCode's watchers expect. `busy` is read as "running or
/// not", `waiting` as "waiting or not"; the idle words only have to differ.
const BUSY: &str = "running";
const LOADING: &str = "loading";
/// Compaction spins the host tab like a turn, but it is not an answer to a
/// prompt: the host files a completion record for every `running` → `idle`, so
/// a compaction reported as `running` would post a card the user never asked
/// for. Its own word lets the host spin without counting it as a response.
const COMPACTING: &str = "compacting";
const IDLE: &str = "idle";
const WAITING: &str = "waiting";
const READY: &str = "ready";

/// Longest header line DevezCode renders. Cut by characters, not bytes, so a
/// Korean prompt is never split mid-glyph.
const SUMMARY_CHARS: usize = 200;

/// 휴대폰 대화 보기에 넘기는 최근 블록 수와 블록 하나의 글자 수 상한.
const CHAT_ITEMS: usize = 80;
const CHAT_TEXT_CHARS: usize = 12_000;
/// 흐르는 답만 바뀐 프레임은 이 간격으로만 쓴다. 확정된 블록과 질문은 바로 쓴다.
const CHAT_LIVE_INTERVAL: Duration = Duration::from_millis(250);
/// 휴대폰이 보낼 수 있는 설정 명령과 백그라운드 작업 멈추기, DevezCode 스크롤 덮개가 화면을
/// 넘겨줄 때의 스크롤 위치. DevezCode가 넘긴 파일의 다른 줄은 버린다.
const PHONE_COMMANDS: [&str; 8] = [
    "/provider", "/model", "/effort", "/ultracode", "/vibemode", "/agent", "/stop-task", "/scroll-row",
];
pub const PREPARE_TURN: &str = "/prepare-turn";

static REPORTER: Mutex<Option<Reporter>> = Mutex::new(None);

struct Reporter {
    base: PathBuf,
    room: String,
    owner_token: String,
    /// Mirrors of what is already on disk. A turn ticks several times a second
    /// and almost none of those ticks change anything, so the files are only
    /// rewritten when a value actually moves.
    session: String,
    activity: Activity,
    waiting: bool,
    chat: Chat,
    /// 마지막으로 확인한 터미널 크기와, 그 크기가 휴대폰 화면인지.
    phone: ((u16, u16), bool),
}

/// 화면에 넘긴 블록은 상태에 남지 않으므로 휴대폰 대화 보기용으로 여기 모은다.
#[derive(Default)]
struct Chat {
    prepare_id: u32,
    offers_preparation: bool,
    items: Vec<(u64, Value)>,
    live: Vec<Value>,
    question: Option<Value>,
    busy: bool,
    /// 설정 시트가 그릴 지금 설정과 고를 수 있는 값.
    settings: Value,
    /// 하위 에이전트 목록과 백그라운드 명령. 경과 시간이 초마다 바뀌어 흐르는 답처럼 간격을 두고 쓴다.
    subagents: Value,
    /// 설정 시트가 보내 아직 적용하지 않은 명령.
    commands: VecDeque<String>,
    settings_provider: Option<ModelProvider>,
    dirty: bool,
    written_at: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Activity {
    Idle,
    Running,
    Compacting,
    Loading,
}

impl Activity {
    /// Compaction outranks the turn flag, exactly as it does in the activity row:
    /// a runtime that compacts *as* a turn is still compacting, and reporting
    /// that as an ordinary turn is what puts a stray completion card in the host.
    fn from_host(busy: bool, compacting: bool, loading: bool) -> Self {
        if compacting {
            Self::Compacting
        } else if busy {
            Self::Running
        } else if loading {
            Self::Loading
        } else {
            Self::Idle
        }
    }

    fn status(self) -> &'static str {
        match self {
            Self::Idle => IDLE,
            Self::Running => BUSY,
            Self::Compacting => COMPACTING,
            Self::Loading => LOADING,
        }
    }
}

/// Binds this process to its DevezCode room, if it has one. Call once at
/// startup: the room is fixed for the life of the process.
pub fn init() {
    let Some(folder) = tracking_agent_folder(env::var("DEVEZCODE_TRACKING_AGENT").ok().as_deref())
    else {
        return;
    };
    let Some(room) = room_id() else {
        return;
    };
    let Some(base) = env::var_os("APPDATA")
        .map(|app_data| PathBuf::from(app_data).join("DevezCode").join(folder))
    else {
        return;
    };
    let owner_token = process::id().to_string();
    if !try_claim_owner(&base, &room, &owner_token) {
        return;
    }
    // 이 방의 지난 실행이 남긴 대화와, 닿지 못한 설정 명령을 새 실행에 넘기지 않는다.
    let _ = fs::remove_file(base.join("chat").join(format!("{room}.txt")));
    let _ = fs::remove_file(command_path(&base, &room));

    let reporter = Reporter {
        base,
        room,
        owner_token,
        session: String::new(),
        activity: Activity::Idle,
        waiting: false,
        chat: Chat::default(),
        phone: Default::default(),
    };
    // A previous run that was killed mid-turn leaves `running` behind, and the
    // spinner would spin from the first frame of this one.
    reporter.write("busy", IDLE);
    reporter.write("waiting", READY);
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    *slot = Some(reporter);
}

/// DevezCode가 띄운 방인지. 한 번만 읽어 휠마다 환경을 다시 보지 않는다.
pub fn hosted() -> bool {
    static HOSTED: OnceLock<bool> = OnceLock::new();
    *HOSTED.get_or_init(|| room_id().is_some())
}

/// DevezCode가 스크롤 덮개를 켠 방(`DEVEZCODE_SCROLL_ROWS=1`)에서만 대화 줄을 화면 흐름에
/// 함께 실어 보낸다. 덮개를 모르는 호스트와 다른 터미널에는 보내지 않는다.
pub fn scroll_rows_enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| {
        env::var_os("DEVEZCODE_SCROLL_ROWS").is_some_and(|value| value == "1") && room_id().is_some()
    })
}

/// 지금 터미널 크기가 DevezCode 휴대폰 화면인지. DevezCode는 휴대폰 크기로 바꾸기 직전에 `phone/<room>.txt`에
/// 칸 수를 적고, PC 크기로 되돌리기 직전에 지운다.
pub fn phone_view(size: (u16, u16)) -> bool {
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    slot.as_mut().is_some_and(|reporter| reporter.phone_view(size))
}

/// DevezCode가 `shown.txt`에 적은, 지금 PC나 휴대폰에 보이는 방에 이 방이 있는지. 파일이 없거나 `host`가 적은 것이
/// 아니면(이전 버전, 앱이 비정상 종료된 뒤 남은 파일) `None`이다.
pub fn room_shown(host: Option<u32>) -> Option<bool> {
    let (path, room) = {
        let slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
        let reporter = slot.as_ref()?;
        (reporter.base.join("shown.txt"), reporter.room.clone())
    };
    room_listed(&fs::read_to_string(path).ok()?, &room, host)
}

/// 첫 줄은 DevezCode의 PID, 나머지는 보이는 방이다.
fn room_listed(shown: &str, room: &str, host: Option<u32>) -> Option<bool> {
    let mut lines = shown.lines();
    let writer = lines.next()?.parse::<u32>().ok()?;
    host.is_none_or(|host| host == writer)
        .then(|| lines.any(|line| line == room))
}

/// Returns the DevezCode room this process belongs to, when launched by the host.
/// The same sanitized identifier is used for host state files and browser MCP calls.
pub fn room_id() -> Option<String> {
    env::var("DEVEZCODE_ROOM_ID")
        .ok()
        .map(|room| sanitize(&room))
        .filter(|room| !room.is_empty())
}

/// DevezCode가 `DEVEZCODE_OPEN_URL`로 위임을 알린 방에서는 웹 링크를 호스트에 넘긴다.
/// 호스트도 같은 클릭으로 열면 두 번 열리므로, 호스트가 'URL 바로 열기' 설정대로 한 번만 연다.
pub fn delegate_open_url(url: &str) -> bool {
    let Some(request) = env::var_os("DEVEZCODE_OPEN_URL").and_then(|_| open_url_osc(url)) else {
        return false;
    };
    let mut out = std::io::stdout();
    out.write_all(request.as_bytes()).and_then(|()| out.flush()).is_ok()
}

/// 제어 문자는 OSC를 끊고 뒤를 터미널 명령으로 만들 수 있어 넘기지 않는다.
fn open_url_osc(url: &str) -> Option<String> {
    ((url.starts_with("http://") || url.starts_with("https://")) && !url.contains(char::is_control))
        .then(|| format!("\x1b]777;devez-open-url-v1;{url}\x07"))
}

/// Publishes the session state DevezCode paints around the terminal. Called
/// from every frame; cheap when nothing changed.
pub fn sync(thread_id: &str, busy: bool, compacting: bool, loading: bool, waiting: bool) {
    with(|reporter| reporter.sync(thread_id, busy, compacting, loading, waiting));
}

/// 휴대폰 대화 보기가 읽는 최근 대화와 지금의 질문을 `chat/<room>.txt`에 JSON으로 쓴다.
/// 화면을 그리기 전에 불러, DevezCode가 화면 변화를 보고 읽을 때 이미 새 내용이 있게 한다.
pub fn publish_chat(
    state: &AppState,
    committed: &[Block],
    discarded: &[u64],
    live: &[LiveBlockView],
) {
    with(|reporter| reporter.publish_chat(state, committed, discarded, live));
}

/// 휴대폰 설정 시트가 DevezCode를 거쳐 `command/<room>.txt`에 남긴 명령을 하나씩 꺼낸다.
/// 컴포저에 글자로 치지 않으므로 PC에서 쓰던 입력과 섞이지 않는다.
pub(crate) fn take_command(provider: ModelProvider) -> Option<String> {
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    slot.as_mut()?.take_command_for(provider)
}

/// 첫 모델 목록을 기다리는 동안에는 일반 명령을 대기열에 남긴다.
pub fn take_preparation() -> bool {
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    slot.as_mut().is_some_and(Reporter::take_preparation)
}

pub fn command_pending() -> bool {
    let slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    slot.as_ref().is_some_and(Reporter::command_pending)
}

pub fn has_queued_setting() -> bool {
    let slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    let next = slot.as_ref().and_then(|reporter| reporter.chat.commands.front());
    matches!(next.and_then(|line| line.split_whitespace().next()),
        Some("/provider" | "/model" | "/effort" | "/ultracode" | "/agent"))
}

/// The notice that stands for a prompt DevezCode sends by itself after reopening a
/// session, so it does not read as something the user typed. The texts are DevezCode's
/// `ResumePrompt` and `ClaudeResumePrompt`; any other wording stays an ordinary prompt.
pub(crate) fn restart_notice(text: &str) -> Option<&'static str> {
    match text.trim() {
        "[DevezCode] 업데이트로 세션을 다시 시작하면서 진행 중이던 작업이 중단되었습니다. 어디까지 진행되었는지 먼저 확인해, 이미 끝난 일은 되풀이하지 말고 이어서 진행하세요. 이어서 할 작업이 없으면 간단히 응답하세요."
        | "[DevezCode] 세션이 비정상 종료되어 다시 시작했습니다. 하던 작업이 있으면 이어서 계속하고, 없으면 간단히 응답하세요." => Some("Session restarted"),
        _ => None,
    }
}

/// Records the prompt that was just sent, which DevezCode shows in the session
/// header. Blank prompts and DevezCode's own are ignored so the header keeps the
/// last one the user wrote.
pub fn note_prompt(text: &str) {
    if restart_notice(text).is_some() {
        return;
    }
    let summary = summarize(text);
    if summary.is_empty() {
        return;
    }
    with(|reporter| {
        reporter.write("lastmsg", &summary);
    });
}

/// Mirror of the last payload handed to the host, so a turn that ends with the
/// same numbers does not touch the file (the host re-reads on every write).
static LAST_RATE_LIMITS: Mutex<Option<String>> = Mutex::new(None);

/// Publishes Claude account rate limits into the file DevezCode's usage card
/// already watches (`%APPDATA%\DevezCode\claude\ratelimit.json`), the same file
/// the `claude` CLI's statusLine hook writes.
///
/// **Claude runtime only.** The Claude Agent SDK reports fresh limits when a turn
/// ends, while the host has no hook for us and would otherwise sit on its own
/// 3-minute API poll. Codex reports its limits through `account/rateLimits/read`
/// on a different schema and a different account, and never reaches here — the
/// only caller is the `claude/account/updated` notification.
pub fn publish_claude_rate_limits(usage: Option<&Value>) {
    // Outside DevezCode there is no card to feed, and the real `claude` sessions
    // own that file.
    if room_id().is_none() {
        return;
    }
    let Some(usage) = usage else {
        return;
    };
    // A turn whose usage never arrived (SDK error, interrupted turn) must leave
    // the last good numbers alone rather than publish an empty window as 0%.
    let Some(payload) = claude_rate_limit_payload(usage) else {
        return;
    };
    let mut last = LAST_RATE_LIMITS
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    if last.as_deref() == Some(payload.as_str()) {
        return;
    }
    let Some(dir) = env::var_os("APPDATA")
        .map(|app_data| PathBuf::from(app_data).join("DevezCode").join("claude"))
    else {
        return;
    };
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    // Written whole and renamed into place: the host parses this file from a
    // watcher, and a torn read would drop the window it was reading.
    // The temp name carries the pid so a concurrent `claude` hook writing the
    // same folder cannot collide with us.
    let temp = dir.join(format!("ratelimit.{}.tmp", process::id()));
    let path = dir.join("ratelimit.json");
    if fs::write(&temp, &payload).is_err() {
        let _ = fs::remove_file(&temp);
        return;
    }
    if fs::rename(&temp, &path).is_err() {
        let _ = fs::remove_file(&temp);
        return;
    }
    *last = Some(payload);
}

/// Translates the SDK's usage shape into the host's: `utilization` (0-100 float)
/// becomes `used_percentage`, and the RFC 3339 `resets_at` becomes unix seconds.
/// Returns `None` when no window carries a usable number, which keeps a partial
/// or unrelated payload from reaching the card.
fn claude_rate_limit_payload(usage: &Value) -> Option<String> {
    let mut limits = serde_json::Map::new();
    for window_name in ["five_hour", "seven_day"] {
        let Some(window) = usage.pointer(&format!("/rate_limits/{window_name}")) else {
            continue;
        };
        // Never rounded: the host compares consecutive samples to tell a real
        // early reset from the provider's occasional bogus dip.
        let Some(used) = window
            .get("utilization")
            .and_then(Value::as_f64)
            .filter(|value| value.is_finite())
        else {
            continue;
        };
        let mut entry = json!({ "used_percentage": used.clamp(0.0, 100.0) });
        if let Some(resets_at) = window.get("resets_at").and_then(reset_epoch_seconds) {
            entry["resets_at"] = json!(resets_at);
        }
        limits.insert(window_name.to_owned(), entry);
    }
    if limits.is_empty() {
        return None;
    }
    serde_json::to_string(&json!({ "rate_limits": Value::Object(limits) })).ok()
}

/// `resets_at` is an RFC 3339 string today; a raw epoch is accepted too so a
/// server-side shape change degrades to the number instead of dropping the window.
fn reset_epoch_seconds(value: &Value) -> Option<i64> {
    if let Some(text) = value.as_str() {
        return chrono::DateTime::parse_from_rfc3339(text)
            .ok()
            .map(|instant| instant.timestamp());
    }
    value
        .as_f64()
        .filter(|seconds| seconds.is_finite() && *seconds > 0.0)
        .map(|seconds| seconds as i64)
}

/// Clears the transient state on the way out, so a closed session does not sit
/// there spinning in the host.
pub fn finish() {
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(mut reporter) = slot.take() {
        reporter.activity = Activity::Idle;
        reporter.waiting = false;
        reporter.write("busy", IDLE);
        reporter.write("waiting", READY);
        // 끝난 세션의 대화와 질문이 폰에 남아 답을 받지 않게 지운다.
        if owns_room(&reporter.base, &reporter.room, &reporter.owner_token) {
            let _ = fs::remove_file(reporter.base.join("chat").join(format!("{}.txt", reporter.room)));
            let _ = fs::remove_file(command_path(&reporter.base, &reporter.room));
        }
        release_owner(&reporter.base, &reporter.room, &reporter.owner_token);
    }
}

fn with(action: impl FnOnce(&mut Reporter)) {
    // A panic elsewhere must not silence the status files for the rest of the
    // run; the data behind the lock is four plain fields.
    let mut slot = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(reporter) = slot.as_mut() {
        action(reporter);
    }
}

impl Reporter {
    fn sync(
        &mut self,
        thread_id: &str,
        busy: bool,
        compacting: bool,
        loading: bool,
        waiting: bool,
    ) {
        // Cache only successful writes: Windows readers can temporarily prevent
        // the atomic rename, and the next activity tick must retry that state.
        if !thread_id.is_empty() && self.session != thread_id && self.write("sessions", thread_id) {
            self.session = thread_id.to_owned();
        }
        // Async Codex questions outlive their runtime turn. The host clears its
        // waiting badge and posts completion on running -> idle, so the pending
        // interaction must keep the host active until it is answered or closed.
        let activity = Activity::from_host(busy || waiting, compacting, loading);
        if self.activity != activity && self.write("busy", activity.status()) {
            self.activity = activity;
        }
        if self.waiting != waiting && self.write("waiting", if waiting { WAITING } else { READY }) {
            self.waiting = waiting;
        }
        // 간격 때문에 미룬 흐르는 답을 틱에서 마저 쓴다.
        self.flush_chat(false);
    }

    fn publish_chat(
        &mut self,
        state: &AppState,
        committed: &[Block],
        discarded: &[u64],
        live: &[LiveBlockView],
    ) {
        let question = state.mobile_question();
        let busy = state.host_busy();
        let settings = state.mobile_settings();
        let offers_preparation = state.can_prepare_mobile_turn();
        // 같은 프로세스에서 새 대화를 열거나 모델을 바꾸면 이전 화면의 신호는 만료된다.
        if offers_preparation && (!self.chat.offers_preparation
            || self.chat.settings["model"] != settings["model"]
            || self.chat.settings["effort"] != settings["effort"])
        {
            self.chat.prepare_id = self.chat.prepare_id.wrapping_add(1).max(1);
        }
        let subagents = state.mobile_subagents();
        self.chat.items.retain(|(id, _)| !discarded.contains(id));
        for block in committed {
            merge_chat(&mut self.chat.items, block);
        }
        let overflow = self.chat.items.len().saturating_sub(CHAT_ITEMS);
        self.chat.items.drain(..overflow);
        if committed.iter().any(|block| matches!(block.kind, BlockKind::ProgressGroup)) {
            trim_progress_steps(&mut self.chat.items);
        }
        let live: Vec<Value> = live.iter().map(|view| view.block)
            .chain(state.preview_prompts()).filter_map(chat_item).collect();
        let prompt_id = |items: &[Value]| items.last().filter(|item| item["kind"] == "user")
            .and_then(|item| item["id"].as_u64());
        let settled = !committed.is_empty()
            || !discarded.is_empty()
            || prompt_id(&live) != prompt_id(&self.chat.live)
            || question != self.chat.question
            || busy != self.chat.busy
            || offers_preparation != self.chat.offers_preparation
            || settings != self.chat.settings;
        self.chat.dirty |= settled || live != self.chat.live || subagents != self.chat.subagents;
        self.chat.live = live;
        self.chat.subagents = subagents;
        self.chat.question = question;
        self.chat.busy = busy;
        self.chat.offers_preparation = offers_preparation;
        self.chat.settings = settings;
        self.flush_chat(settled);
    }

    /// 프레임마다 부르므로 크기가 바뀐 때에만 파일을 읽는다. 앱이 갑자기 꺼져 파일이 남아도 칸 수가 다른 화면은
    /// 휴대폰으로 보지 않는다.
    fn phone_view(&mut self, size: (u16, u16)) -> bool {
        if self.phone.0 != size {
            let columns = fs::read_to_string(self.base.join("phone").join(format!("{}.txt", self.room)));
            self.phone = (size, columns.is_ok_and(|columns| columns.trim() == size.0.to_string()));
        }
        self.phone.1
    }

    fn command_pending(&self) -> bool {
        !self.chat.commands.is_empty() || command_path(&self.base, &self.room).exists()
    }

    fn take_command_for(&mut self, provider: ModelProvider) -> Option<String> {
        // 같은 묶음의 제공자 전환이 실패한 경우 기존 대화에 후속 설정을 적용하지 않는다.
        // 다음 제공자 선택이나 독립 명령은 보존하고 새 파일에는 영향을 주지 않는다.
        if self.chat.settings_provider.take().is_some_and(|target| target != provider) {
            while matches!(self.chat.commands.front().and_then(|line| line.split_whitespace().next()),
                Some("/model" | "/effort" | "/ultracode" | "/agent"))
            {
                self.chat.commands.pop_front();
            }
        }
        let command = self.take_command()?;
        if !self.chat.commands.is_empty() {
            self.chat.settings_provider = match command.as_str() {
                "/provider claude" => Some(ModelProvider::Claude),
                "/provider codex" => Some(ModelProvider::Codex),
                "/provider antigravity" => Some(ModelProvider::Antigravity),
                _ => None,
            };
        }
        Some(command)
    }

    fn take_command(&mut self) -> Option<String> {
        if self.take_preparation() {
            return Some(PREPARE_TURN.to_owned());
        }
        self.chat.commands.pop_front()
    }

    fn take_preparation(&mut self) -> bool {
        let path = command_path(&self.base, &self.room);
        if self.chat.commands.is_empty() && path.exists() && owns_room(&self.base, &self.room, &self.owner_token) {
            // 이름을 바꿔 가져가야 DevezCode가 그사이 덧붙인 줄을 함께 지우지 않는다.
            let taken = path.with_extension("taking");
            if fs::rename(&path, &taken).is_ok() {
                let text = fs::read_to_string(&taken).unwrap_or_default();
                let _ = fs::remove_file(&taken);
                self.chat.commands.extend(
                    text.lines().map(str::trim).filter(|line| phone_command(line)).map(str::to_owned),
                );
                // 전송 대상을 바꿀 수 있는 설정이 함께 왔다면 준비 신호만 버린다.
                if self.chat.commands.is_empty() && self.chat.offers_preparation {
                    let expected = format!("{PREPARE_TURN} {}", self.chat.prepare_id);
                    return text.lines().any(|line| line == expected);
                }
            }
        }
        false
    }

    fn flush_chat(&mut self, now: bool) {
        if !self.chat.dirty
            || (!now && self.chat.written_at.is_some_and(|at| at.elapsed() < CHAT_LIVE_INTERVAL))
        {
            return;
        }
        let items: Vec<&Value> = self.chat.items.iter().map(|(_, item)| item).collect();
        let mut chat = json!({
            "v": 1,
            "busy": self.chat.busy,
            "items": items,
            "live": self.chat.live,
            "question": self.chat.question,
            "settings": self.chat.settings,
            "subagents": self.chat.subagents,
        });
        // 준비 상태만으로 휴대폰의 모델 설정 창과 아이콘을 다시 그리지 않게 한다.
        if self.chat.offers_preparation {
            chat["prepareTurn"] = json!(self.chat.prepare_id);
        }
        if self.write("chat", &chat.to_string()) {
            self.chat.dirty = false;
            self.chat.written_at = Some(Instant::now());
        }
    }

    fn write(&self, kind: &str, value: &str) -> bool {
        if !owns_room(&self.base, &self.room, &self.owner_token) {
            return false;
        }
        let dir = self.base.join(kind);
        if fs::create_dir_all(&dir).is_err() {
            return false;
        }
        // Written whole and renamed into place: a reader that catches a
        // truncated `busy` file reads it as idle and drops the spinner
        // mid-turn.
        let temp = dir.join(format!("{}.tmp", self.room));
        let path = dir.join(format!("{}.txt", self.room));
        if fs::write(&temp, value).is_err() {
            let _ = fs::remove_file(&temp);
            return false;
        }
        if fs::rename(&temp, &path).is_err() {
            let _ = fs::remove_file(&temp);
            return false;
        }
        true
    }
}

/// 렌더러의 기록 병합과 같은 규칙으로 넣는다. 같은 id는 바꾸고, 진행 묶음은 이미 넘긴
/// 자식들의 첫 자리에 접어 넣는다.
fn merge_chat(items: &mut Vec<(u64, Value)>, block: &Block) {
    let Some(item) = chat_item(block) else {
        return;
    };
    // 묶음에 든 줄이 턴이 끝난 뒤에 바뀌면 그 안에서 고친다.
    let held = items
        .iter_mut()
        .filter(|(_, item)| item["kind"] == "progress")
        .filter_map(|(_, item)| item.get_mut("children")?.as_array_mut())
        .flatten()
        .find(|row| row["id"] == block.id());
    if let Some(row) = held {
        *row = item;
        return;
    }
    let ids: HashSet<u64> = std::iter::once(block.id())
        .chain(block.children().iter().map(Block::id))
        .collect();
    match items.iter().position(|(id, _)| ids.contains(id)) {
        Some(at) => {
            items.retain(|(id, _)| !ids.contains(id));
            items.insert(at.min(items.len()), (block.id(), item));
        }
        // 긴 턴에서 이미 밀려난 줄들의 묶음이다. 끝에 붙이면 최종 답변 뒤에 옛 진행이 나온다.
        None if matches!(block.kind, BlockKind::ProgressGroup)
            && items.iter().rfind(|(_, item)| item["kind"] == "user" || item["kind"] == "assistant").is_some_and(
                |(id, item)| item["kind"] == "assistant" && block.children().iter().all(|row| row.id() < *id),
            ) => {}
        None => items.push((block.id(), item)),
    }
}

/// 묶음에 든 도구 줄은 출력이 커서, 낱개로 보낼 때와 같은 개수만 최근 것부터 남긴다. 글은 모두 둔다.
fn trim_progress_steps(items: &mut [(u64, Value)]) {
    let mut room = CHAT_ITEMS;
    for (_, item) in items.iter_mut().rev().filter(|(_, item)| item["kind"] == "progress") {
        let Some(rows) = item.get_mut("children").and_then(Value::as_array_mut) else {
            continue;
        };
        let step = |row: &Value| row["kind"] != "assistant";
        let steps = rows.iter().filter(|row| step(row)).count();
        let mut drop = steps.saturating_sub(room);
        room = room.saturating_sub(steps);
        rows.retain(|row| {
            let dropped = drop > 0 && step(row);
            drop -= usize::from(dropped);
            !dropped
        });
    }
}

/// 휴대폰 대화 보기가 그릴 블록 하나. 생각, 환영, 모델 바뀜 같은 화면 장식은 뺀다.
fn chat_item(block: &Block) -> Option<Value> {
    if matches!(block.kind, BlockKind::User)
        && let Some(title) = restart_notice(&block.body)
    {
        return Some(json!({ "id": block.id(), "kind": "error", "title": title, "body": "" }));
    }
    let kind = match block.kind {
        BlockKind::User => "user",
        BlockKind::Assistant => "assistant",
        BlockKind::ProgressGroup => "progress",
        BlockKind::Plan => "plan",
        BlockKind::Tool => "tool",
        BlockKind::FileChange => "file",
        BlockKind::Warning | BlockKind::Error => "error",
        // 명령 결과 알림(사용량, 세션 정보, 컨텍스트 압축 등). 빼면 폰에서 보낸 명령이 아무 일도 없던 것처럼 보인다.
        BlockKind::System => "system",
        BlockKind::Welcome
        | BlockKind::Update
        | BlockKind::PeerResponse
        | BlockKind::Reasoning
        | BlockKind::ModelChange => return None,
    };
    let mut item = json!({
        "id": block.id(),
        "kind": kind,
        "title": clip(&block.title),
        "body": clip(&block.body),
    });
    if block.assistant_phase() == AssistantPhase::Commentary {
        item["commentary"] = json!(true);
    }
    if let Some(duration) = block.response_duration() {
        item["ms"] = json!(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX));
    }
    let children: Vec<Value> = block.children().iter().filter_map(chat_item).collect();
    if !children.is_empty() {
        item["children"] = Value::Array(children);
    }
    Some(item)
}

fn clip(text: &str) -> String {
    match text.char_indices().nth(CHAT_TEXT_CHARS) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text.to_owned(),
    }
}

/// Room ids reach the file system as names, and DevezCode strips the same set
/// on its side when it looks them up.
fn sanitize(room: &str) -> String {
    room.chars()
        .filter(|character| character.is_alphanumeric() || *character == '_' || *character == '-')
        .collect()
}

/// First non-blank line of a prompt, capped for the one-line header.
fn summarize(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_default()
        .chars()
        .take(SUMMARY_CHARS)
        .collect()
}

/// The agent ids DevezCode may announce us under. `devezvibe` is the current
/// one; `devezcli` is what hosts released before the rename still send, and it
/// also names the state folder they watch — so the folder is derived from the
/// value instead of hard-coded, and either host version lines up.
const TRACKING_AGENTS: [&str; 2] = ["devezvibe", "devezcli"];

fn tracking_agent_folder(agent: Option<&str>) -> Option<&'static str> {
    let agent = agent?;
    TRACKING_AGENTS
        .into_iter()
        .find(|known| agent.eq_ignore_ascii_case(known))
}

fn owner_path(base: &std::path::Path, room: &str) -> PathBuf {
    base.join("owners").join(format!("{room}.txt"))
}

fn command_path(base: &std::path::Path, room: &str) -> PathBuf {
    base.join("command").join(format!("{room}.txt"))
}

fn phone_command(line: &str) -> bool {
    !line.contains(char::is_control)
        && line.split_whitespace().next().is_some_and(|name| PHONE_COMMANDS.contains(&name))
}

fn try_claim_owner(base: &std::path::Path, room: &str, token: &str) -> bool {
    let path = owner_path(base, room);
    let Some(dir) = path.parent() else {
        return false;
    };
    if fs::create_dir_all(dir).is_err() {
        return false;
    }
    let Ok(mut file) = OpenOptions::new().write(true).create_new(true).open(&path) else {
        return false;
    };
    if file.write_all(token.as_bytes()).is_ok() {
        true
    } else {
        drop(file);
        let _ = fs::remove_file(path);
        false
    }
}

fn owns_room(base: &std::path::Path, room: &str, token: &str) -> bool {
    fs::read_to_string(owner_path(base, room)).is_ok_and(|owner| owner.trim() == token)
}

fn release_owner(base: &std::path::Path, room: &str, token: &str) {
    if owns_room(base, room, token) {
        let _ = fs::remove_file(owner_path(base, room));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn room_ids_lose_path_characters() {
        assert_eq!(sanitize("room-1_a"), "room-1_a");
        assert_eq!(sanitize("../etc/room 2"), "etcroom2");
        assert_eq!(sanitize("///"), "");
    }

    #[test]
    fn only_plain_web_links_go_to_the_host() {
        assert_eq!(
            open_url_osc("https://claude.ai/artifact/a?b=1;c").as_deref(),
            Some("\x1b]777;devez-open-url-v1;https://claude.ai/artifact/a?b=1;c\x07")
        );
        assert_eq!(open_url_osc("file:///C:/Temp/preview.html"), None);
        assert_eq!(open_url_osc("https://a.dev/\x07\x1b]0;title"), None);
        assert_eq!(open_url_osc("https://a.dev/\u{9c}"), None);
    }

    #[test]
    fn chat_folds_progress_children_in_place_and_skips_decoration() {
        let tool = Block::new(BlockKind::Tool, "Bash", "ls");
        let note = Block::new(BlockKind::Assistant, "", "보는 중");
        let mut items = Vec::new();
        merge_chat(&mut items, &Block::new(BlockKind::User, "", "질문"));
        merge_chat(&mut items, &tool);
        merge_chat(&mut items, &note);
        merge_chat(&mut items, &Block::new(BlockKind::Reasoning, "", "생각"));
        merge_chat(&mut items, &Block::progress_group(vec![tool.clone(), note.clone()]));
        merge_chat(&mut items, &Block::new(BlockKind::Assistant, "", "답"));
        merge_chat(&mut items, &Block::new(BlockKind::Welcome, "", "환영"));
        // 명령 결과 알림은 폰에 남겨 보낸 명령이 무슨 일을 했는지 보이게 한다.
        merge_chat(&mut items, &Block::new(BlockKind::System, "Usage", "5h 40%"));
        let kinds: Vec<&str> = items.iter().map(|(_, item)| item["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["user", "progress", "assistant", "system"]);
        assert_eq!(items[1].1["children"].as_array().unwrap().len(), 2);
        let mut late = Block::new(BlockKind::Tool, "Bash", "ls -la");
        late.adopt_id(&tool);
        merge_chat(&mut items, &late);
        assert_eq!((items.len(), &items[1].1["children"][0]["body"]), (4, &json!("ls -la")));
        assert!(clip(&"가".repeat(CHAT_TEXT_CHARS + 5)).ends_with('…'));
    }

    /// 긴 턴의 묶음은 도구 줄을 낱개일 때만큼만 보내고, 이미 밀려난 앞부분은 답변 뒤에 붙이지 않는다.
    #[test]
    fn chat_bounds_the_tool_rows_a_group_carries() {
        let tools = |count: usize| (0..count).map(|index| Block::new(BlockKind::Tool, format!("도구 {index}"), "")).collect::<Vec<_>>();
        let (early, mut late) = (tools(3), tools(CHAT_ITEMS + 5));
        late.insert(0, Block::new(BlockKind::Assistant, "", "첫 글"));
        let mut items = Vec::new();
        for row in &late {
            merge_chat(&mut items, row);
        }
        merge_chat(&mut items, &Block::new(BlockKind::Assistant, "", "답"));
        items.drain(..items.len() - CHAT_ITEMS);
        merge_chat(&mut items, &Block::progress_group(early));
        merge_chat(&mut items, &Block::progress_group(late));
        trim_progress_steps(&mut items);
        let kinds: Vec<&str> = items.iter().map(|(_, item)| item["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["progress", "assistant"]);
        let rows = items[0].1["children"].as_array().unwrap();
        assert_eq!((rows.len(), &rows[0]["body"], &rows[1]["title"]), (CHAT_ITEMS + 1, &json!("첫 글"), &json!("도구 5")));
    }

    #[test]
    fn a_host_restart_prompt_reaches_the_phone_as_a_notice() {
        let text = "[DevezCode] 세션이 비정상 종료되어 다시 시작했습니다. 하던 작업이 있으면 이어서 계속하고, 없으면 간단히 응답하세요.";
        let item = chat_item(&Block::new(BlockKind::User, "Claude", text)).unwrap();
        assert_eq!((&item["kind"], &item["title"], &item["body"]), (&json!("error"), &json!("Session restarted"), &json!("")));
        assert_eq!(chat_item(&Block::new(BlockKind::User, "Claude", "[DevezCode] 확인해줘")).unwrap()["kind"], "user");
    }

    #[test]
    fn summary_takes_the_first_real_line() {
        assert_eq!(summarize("\n\n  빌드 고쳐줘  \n다음 줄"), "빌드 고쳐줘");
        assert_eq!(summarize("   "), "");
    }

    #[test]
    fn summary_cuts_on_character_boundaries() {
        let long = "가".repeat(SUMMARY_CHARS + 50);
        assert_eq!(summarize(&long).chars().count(), SUMMARY_CHARS);
    }

    #[test]
    fn host_activity_keeps_resume_loading_distinct_from_a_turn() {
        assert_eq!(Activity::from_host(false, false, false).status(), "idle");
        assert_eq!(Activity::from_host(true, false, false).status(), "running");
        assert_eq!(Activity::from_host(false, false, true).status(), "loading");
        assert_eq!(Activity::from_host(true, false, true).status(), "running");
    }

    /// Compaction is reported as itself whether or not the runtime wraps it in a
    /// turn, so the host never files a completion record for it.
    #[test]
    fn host_activity_reports_compaction_apart_from_a_turn() {
        assert_eq!(
            Activity::from_host(false, true, false).status(),
            "compacting"
        );
        assert_eq!(
            Activity::from_host(true, true, false).status(),
            "compacting"
        );
        assert_eq!(
            Activity::from_host(false, true, true).status(),
            "compacting"
        );
    }

    #[test]
    fn mobile_chat_moves_the_sent_prompt_from_live_to_history_once() {
        use crate::state::Action;
        use crossterm::event::{KeyCode, KeyEvent};

        let room = "mobile-prompt";
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = env::temp_dir().join(format!("devezvibe-mobile-{}-{nonce}", process::id()));
        assert!(try_claim_owner(&base, room, "root"));
        let mut reporter = Reporter {
            base: base.clone(),
            room: room.into(),
            owner_token: "root".into(),
            session: String::new(),
            activity: Activity::Idle,
            waiting: false,
            chat: Chat::default(),
            phone: Default::default(),
        };
        let mut state = AppState::new(String::new(), "cwd".into(), "account".into(),
            Vec::new(), "gpt-6-astra", None);
        let mut frame = |state: &mut AppState| {
            let committed = state.drain_committed();
            reporter.publish_chat(state, &committed, &[], &state.view().live_blocks);
            let data = fs::read(base.join("chat/mobile-prompt.txt")).unwrap();
            serde_json::from_slice::<Value>(&data).unwrap()
        };
        state.set_host_loading(true);
        state.editor.set_text("다음 질문");
        assert_eq!(frame(&mut state)["live"], json!([]));
        assert!(matches!(state.handle_key(KeyEvent::from(KeyCode::Enter)), Action::Submit(_)));
        let sent = frame(&mut state);
        assert_eq!(sent["live"][0]["body"], "다음 질문");
        assert_eq!(sent["items"], json!([]));
        state.set_host_loading(false);
        let settled = frame(&mut state);
        assert_eq!(settled["live"], json!([]));
        assert_eq!(settled["items"], sent["live"]);
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn host_question_lifecycle_keeps_unanswered_turns_active() {
        use crate::state::{Action, AppState};
        use crossterm::event::{KeyCode, KeyEvent};

        for asynchronous in [false, true] {
            for outcome in ["answer", "cancel", "send_failure", "disconnect"] {
                let nonce = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos();
                let base =
                    env::temp_dir().join(format!("devezvibe-question-{}-{nonce}", process::id()));
                let room = "question-test";
                assert!(try_claim_owner(&base, room, "root"));
                let mut reporter = Reporter {
                    base: base.clone(),
                    room: room.into(),
                    owner_token: "root".into(),
                    session: String::new(),
                    activity: Activity::Idle,
                    waiting: false,
                    chat: Chat::default(),
                    phone: Default::default(),
                };
                assert!(reporter.write("busy", IDLE));
                assert!(reporter.write("waiting", READY));
                let mut state = AppState::new(
                    "main-thread".into(),
                    "cwd".into(),
                    "account".into(),
                    Vec::new(),
                    "gpt-6-astra",
                    None,
                );
                state.set_turn_started("live-turn".into());
                let mut check = |state: &AppState, activity: &str, waiting: &str| {
                    reporter.sync(
                        state.host_session_id(),
                        state.busy,
                        state.compacting(),
                        state.host_loading(),
                        state.awaiting_input(),
                    );
                    for (kind, expected) in [("busy", activity), ("waiting", waiting)] {
                        assert_eq!(
                            fs::read_to_string(base.join(kind).join(format!("{room}.txt")))
                                .unwrap(),
                            expected,
                            "async={asynchronous}, outcome={outcome}, kind={kind}"
                        );
                    }
                };
                check(&state, BUSY, READY);
                let question = json!({"threadId": "main-thread", "item": {
                    "id": "question", "type": "agentMessage", "delivery": "async",
                    "questions": [{"title": "선택하세요", "options": ["첫째", "둘째"]}]
                }});
                if asynchronous {
                    state.reject_unanswered_question("item/completed", &question);
                } else {
                    state.begin_server_request(json!(41), "item/tool/requestUserInput", &json!({
                        "questions": [{"id": "q", "header": "질문", "question": "선택하세요",
                            "options": [{"label": "첫째", "description": ""}, {"label": "둘째", "description": ""}]}]
                    }));
                }
                check(&state, BUSY, WAITING);
                if asynchronous {
                    state.reject_unanswered_question("turn/completed", &json!({
                        "threadId": "main-thread", "turn": {"id": "live-turn", "status": "interrupted"}
                    }));
                    assert!(!state.busy, "실제 제공자 턴은 종료되어야 함");
                    state.reject_unanswered_question("item/completed", &question);
                }
                // Idle renderer ticks and duplicate events must never publish a
                // completion while the question is still visible.
                for _ in 0..100 {
                    state.render_tick();
                    check(&state, BUSY, WAITING);
                }
                if outcome == "disconnect" {
                    state.fallback_from_codex("Connection closed");
                } else {
                    let action = state.handle_key(KeyEvent::from(if outcome == "cancel" {
                        KeyCode::Esc
                    } else {
                        KeyCode::Enter
                    }));
                    assert!(!state.awaiting_input());
                    if outcome != "cancel" {
                        match action {
                            Action::Submit(text) => {
                                state.turn_input(text);
                            }
                            Action::RpcResponse { result, .. } => {
                                if outcome == "send_failure" {
                                    state.restore_failed_question_response(&result);
                                }
                            }
                            _ => panic!("답변 전송 동작 누락"),
                        }
                        if outcome == "send_failure" {
                            state.set_request_failed("시험 전송 실패");
                            assert!(state.editor.text().contains("첫째"));
                        } else {
                            check(&state, BUSY, READY);
                        }
                    }
                    if state.busy {
                        state.handle_notification(
                            "turn/completed",
                            &json!({"turn": {"id": "live-turn", "status": "completed"}}),
                        );
                    }
                }
                check(&state, IDLE, READY);
                fs::remove_dir_all(base).unwrap();
            }
        }
    }

    /// 휴대폰은 질문의 선택지를 받아 그리고, 고른 줄의 번호 키로 답한다.
    #[test]
    fn mobile_question_lists_options_and_a_number_key_answers_it() {
        use crate::state::{Action, AppState};
        use crossterm::event::{KeyCode, KeyEvent};

        let mut state = AppState::new(
            "main-thread".into(),
            "cwd".into(),
            "account".into(),
            Vec::new(),
            "gpt-6-astra",
            None,
        );
        assert_eq!(state.mobile_question(), None);
        state.begin_server_request(json!(41), "item/tool/requestUserInput", &json!({
            "questions": [{"id": "q", "header": "범위", "question": "어디까지 할까요?",
                "options": [{"label": "나 안", "description": "파일"}, {"label": "다 안", "description": "직접"}]}]
        }));
        let question = state.mobile_question().expect("질문 대기");
        assert_eq!(question["kind"], "question");
        assert_eq!(question["header"], "범위");
        assert_eq!(question["options"][1]["label"], "다 안");
        assert_eq!(question["typing"], false);
        match state.handle_key(KeyEvent::from(KeyCode::Char('2'))) {
            Action::RpcResponse { result, .. } => assert!(result.to_string().contains("다 안")),
            _ => panic!("번호 키가 답을 보내지 않음"),
        }
        assert_eq!(state.mobile_question(), None);
    }

    /// 휴대폰 설정 시트의 명령 파일은 설정 명령만 한 줄씩 꺼내고, 가져간 파일은 지운다.
    #[test]
    fn phone_commands_are_taken_once_and_only_settings_pass() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = env::temp_dir().join(format!("devezvibe-command-{}-{nonce}", process::id()));
        let room = "command-test";
        assert!(try_claim_owner(&base, room, "root"));
        let mut reporter = Reporter {
            base: base.clone(),
            room: room.into(),
            owner_token: "root".into(),
            session: String::new(),
            activity: Activity::Idle,
            waiting: false,
            chat: Chat::default(),
            phone: Default::default(),
        };
        assert_eq!(reporter.take_command(), None);
        assert!(!reporter.command_pending());
        fs::create_dir_all(base.join("command")).unwrap();
        fs::write(
            command_path(&base, room),
            "/model claude:claude-opus-5-5 xhigh\n/quit\n/agent\u{1b}]0;x\n/vibemode super\n",
        )
        .unwrap();
        assert!(reporter.command_pending());
        assert_eq!(
            reporter.take_command().as_deref(),
            Some("/model claude:claude-opus-5-5 xhigh")
        );
        assert!(!command_path(&base, room).exists());
        assert!(reporter.command_pending());
        assert_eq!(reporter.take_command().as_deref(), Some("/vibemode super"));
        assert!(!reporter.command_pending());
        assert_eq!(reporter.take_command(), None);
        let path = command_path(&base, room);
        fs::write(&path, "/provider codex\n/model gpt-5.6-sol\n/effort low\n/ultracode on\n/agent planner\n/provider antigravity\n/effort low\n/provider claude\n/effort high\n").unwrap();
        assert_eq!(reporter.take_command_for(ModelProvider::Claude).as_deref(), Some("/provider codex"));
        assert_eq!(reporter.take_command_for(ModelProvider::Claude).as_deref(), Some("/provider antigravity"));
        assert_eq!(reporter.take_command_for(ModelProvider::Claude).as_deref(), Some("/provider claude"));
        assert_eq!(reporter.take_command_for(ModelProvider::Claude).as_deref(), Some("/effort high"));
        assert!(!reporter.command_pending());
        fs::write(&path, "/prepare-turn 0\n").unwrap();
        assert_eq!(reporter.take_command(), None);
        let mut state = AppState::new(String::new(), "cwd".into(), "account".into(),
            crate::parse_models(&crate::claude::model_catalog()), "claude:opus", Some("high"));
        state.run_command("/provider claude");
        let chat = || {
            let bytes = fs::read(base.join("chat/command-test.txt")).unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        reporter.publish_chat(&state, &[], &[], &[]);
        let initial = chat();
        assert_eq!(initial["prepareTurn"], 1);
        state.preparing_model = Some((String::new(), state.selected_model_name().to_owned()));
        reporter.publish_chat(&state, &[], &[], &[]);
        assert!(chat().get("prepareTurn").is_none());
        assert_eq!(initial["settings"], chat()["settings"]);
        state.preparing_model = None;
        reporter.publish_chat(&state, &[], &[], &[]);
        assert_eq!(chat()["prepareTurn"], 2);
        fs::write(&path, "/prepare-turn 1\n/prepare-turn 2 extra\n/prepare-turn -1\n").unwrap();
        assert_eq!(reporter.take_command(), None);
        fs::write(&path, "/prepare-turn 2\n/prepare-turn 2\n").unwrap();
        assert_eq!(reporter.take_command().as_deref(), Some(PREPARE_TURN));
        assert_eq!(reporter.take_command(), None);
        fs::write(&path, "/prepare-turn 2\n/provider codex\n").unwrap();
        assert!(!reporter.take_preparation());
        assert!(reporter.command_pending());
        assert_eq!(reporter.take_command().as_deref(), Some("/provider codex"));
        assert_eq!(reporter.take_command(), None);
        fs::remove_dir_all(base).unwrap();
    }

    /// 휴대폰 표시는 적힌 칸 수와 터미널 칸 수가 같을 때만 통하고, 크기가 바뀔 때 다시 읽는다.
    #[test]
    fn phone_view_follows_the_columns_the_host_wrote() {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let base = env::temp_dir().join(format!("devezvibe-phone-{}-{nonce}", process::id()));
        let mut reporter = Reporter {
            base: base.clone(),
            room: "phone-test".into(),
            owner_token: "root".into(),
            session: String::new(),
            activity: Activity::Idle,
            waiting: false,
            chat: Chat::default(),
            phone: Default::default(),
        };
        assert!(!reporter.phone_view((120, 40)));
        let marker = base.join("phone").join("phone-test.txt");
        fs::create_dir_all(marker.parent().unwrap()).unwrap();
        fs::write(&marker, "69").unwrap();
        assert!(reporter.phone_view((69, 52)));
        assert!(reporter.phone_view((69, 30)), "줄 수만 바뀌어도 휴대폰 화면이다");
        assert!(!reporter.phone_view((120, 40)), "표시가 남아도 PC 크기면 PC 화면이다");
        fs::remove_file(&marker).unwrap();
        assert!(!reporter.phone_view((69, 52)));
        fs::remove_dir_all(base).unwrap();
    }

    #[test]
    fn a_room_is_hidden_only_when_its_own_host_leaves_it_out() {
        assert_eq!(room_listed("42\nroom-a\nroom-b\n", "room-b", Some(42)), Some(true));
        assert_eq!(room_listed("42\nroom-a\n", "room-b", Some(42)), Some(false));
        assert_eq!(room_listed("42\n", "room-b", None), Some(false));
        assert_eq!(room_listed("41\nroom-a\n", "room-b", Some(42)), None, "다른 앱이 남긴 파일");
        assert_eq!(room_listed("", "room-b", Some(42)), None, "쓰는 중인 파일");
    }

    /// 설정 시트는 `/vibemode` 인자로 표시 방식을 바꾸고, 바뀐 값을 설정 묶음에서 다시 읽는다.
    #[test]
    fn mobile_settings_follow_a_vibemode_argument() {
        use crate::state::{Action, AppState};

        let mut state = AppState::new(
            "main-thread".into(),
            "cwd".into(),
            "account".into(),
            Vec::new(),
            "gpt-6-astra",
            None,
        );
        assert!(matches!(
            state.run_command("/vibemode super"),
            Action::PersistVibeDisplayModes { .. }
        ));
        let settings = state.mobile_settings();
        assert_eq!(settings["vibe"], "super");
        assert!(settings["agents"].as_array().unwrap().iter().any(|agent| agent["id"] == "builder"));
        state.run_command("/vibemode loud");
        assert_eq!(state.mobile_settings()["vibe"], "super");
    }

    #[test]
    fn claude_rate_limits_reach_the_host_in_its_own_shape() {
        let payload = claude_rate_limit_payload(&json!({
            "rate_limits": {
                "five_hour": { "utilization": 37.25, "resets_at": "2026-08-06T12:00:00Z" },
                "seven_day": { "utilization": 12.0, "resets_at": "2026-08-10T00:00:00Z" },
            }
        }))
        .expect("both windows are usable");
        let parsed: Value = serde_json::from_str(&payload).unwrap();
        // Not rounded: the host's drop guard compares consecutive samples.
        assert_eq!(
            parsed["rate_limits"]["five_hour"]["used_percentage"],
            json!(37.25)
        );
        assert_eq!(
            parsed["rate_limits"]["five_hour"]["resets_at"],
            json!(1_786_017_600_i64)
        );
        assert_eq!(
            parsed["rate_limits"]["seven_day"]["used_percentage"],
            json!(12.0)
        );
    }

    #[test]
    fn windows_without_a_number_are_left_out_rather_than_published_as_zero() {
        let payload = claude_rate_limit_payload(&json!({
            "rate_limits": {
                "five_hour": { "utilization": 5.0 },
                "seven_day": { "resets_at": "2026-08-10T00:00:00Z" },
            }
        }))
        .expect("the five hour window is usable");
        let parsed: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            parsed["rate_limits"]["five_hour"]["used_percentage"],
            json!(5.0)
        );
        // No reset is better than a made-up one, and an empty window is dropped.
        assert!(
            parsed["rate_limits"]["five_hour"]
                .get("resets_at")
                .is_none()
        );
        assert!(parsed["rate_limits"].get("seven_day").is_none());
    }

    #[test]
    fn a_payload_without_usable_windows_is_not_published() {
        assert!(claude_rate_limit_payload(&json!({})).is_none());
        assert!(claude_rate_limit_payload(&json!({ "rate_limits": {} })).is_none());
        // Codex's own shape (`account/rateLimits/read`) must never be mistaken
        // for Claude usage if it ever reached this path.
        assert!(
            claude_rate_limit_payload(&json!({
                "rate_limits": { "primary": { "used_percent": 40 } }
            }))
            .is_none()
        );
    }

    #[test]
    fn a_numeric_reset_is_accepted_as_epoch_seconds() {
        assert_eq!(
            reset_epoch_seconds(&json!("2026-08-06T12:00:00Z")),
            Some(1_786_017_600)
        );
        assert_eq!(
            reset_epoch_seconds(&json!(1_786_017_600_i64)),
            Some(1_786_017_600)
        );
        assert_eq!(reset_epoch_seconds(&json!("not a time")), None);
        assert_eq!(reset_epoch_seconds(&json!(0)), None);
    }

    #[test]
    fn tracking_agent_picks_the_host_state_folder() {
        assert_eq!(tracking_agent_folder(Some("devezvibe")), Some("devezvibe"));
        assert_eq!(tracking_agent_folder(Some("DevezVibe")), Some("devezvibe"));
        // Hosts from before the rename keep their own folder name.
        assert_eq!(tracking_agent_folder(Some("devezcli")), Some("devezcli"));
        assert_eq!(tracking_agent_folder(Some("DevezCLI")), Some("devezcli"));
        assert_eq!(tracking_agent_folder(Some("claude")), None);
        assert_eq!(tracking_agent_folder(None), None);
    }

    #[test]
    fn first_process_owns_the_room_until_it_releases() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = env::temp_dir().join(format!("devezcli-owner-{}-{nonce}", std::process::id()));
        let room = "room-test";

        assert!(try_claim_owner(&base, room, "root"));
        assert!(!try_claim_owner(&base, room, "nested"));
        assert!(owns_room(&base, room, "root"));
        assert!(!owns_room(&base, room, "nested"));

        release_owner(&base, room, "nested");
        assert!(owns_room(&base, room, "root"));
        release_owner(&base, room, "root");
        assert!(try_claim_owner(&base, room, "next-root"));

        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn failed_host_state_writes_are_retried_without_another_state_change() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = env::temp_dir().join(format!("devezvibe-sync-{}-{nonce}", process::id()));
        let room = "room-test";
        assert!(try_claim_owner(&base, room, "root"));
        let mut reporter = Reporter {
            base: base.clone(),
            room: room.to_owned(),
            owner_token: "root".to_owned(),
            session: String::new(),
            activity: Activity::Idle,
            waiting: false,
            chat: Chat::default(),
            phone: Default::default(),
        };
        // A directory at each destination makes the atomic rename fail.
        for kind in ["sessions", "busy", "waiting"] {
            fs::create_dir_all(base.join(kind).join(format!("{room}.txt"))).unwrap();
        }
        reporter.sync("main-thread", true, false, false, true);
        assert!(reporter.session.is_empty());
        assert_eq!(reporter.activity.status(), IDLE);
        assert!(!reporter.waiting);
        for kind in ["sessions", "busy", "waiting"] {
            fs::remove_dir(base.join(kind).join(format!("{room}.txt"))).unwrap();
        }
        reporter.sync("main-thread", true, false, false, true);
        for (kind, expected) in [
            ("sessions", "main-thread"),
            ("busy", BUSY),
            ("waiting", WAITING),
        ] {
            assert_eq!(
                fs::read_to_string(base.join(kind).join(format!("{room}.txt"))).unwrap(),
                expected
            );
        }
        reporter.sync("main-thread", false, false, false, false);
        assert_eq!(
            fs::read_to_string(base.join("busy").join(format!("{room}.txt"))).unwrap(),
            IDLE
        );
        assert_eq!(
            fs::read_to_string(base.join("waiting").join(format!("{room}.txt"))).unwrap(),
            READY
        );
        fs::remove_dir_all(base).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn host_reader_lock_does_not_permanently_lose_the_running_state() {
        use std::os::windows::fs::OpenOptionsExt;

        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let base = env::temp_dir().join(format!("devezvibe-lock-{}-{nonce}", process::id()));
        let room = "room-test";
        assert!(try_claim_owner(&base, room, "root"));
        let mut reporter = Reporter {
            base: base.clone(),
            room: room.to_owned(),
            owner_token: "root".to_owned(),
            session: "main-thread".to_owned(),
            activity: Activity::Idle,
            waiting: false,
            chat: Chat::default(),
            phone: Default::default(),
        };
        assert!(reporter.write("busy", IDLE));
        let path = base.join("busy").join(format!("{room}.txt"));
        // DevezCode reads with FileShare.ReadWrite, excluding delete/rename.
        let reader = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        reporter.sync("main-thread", true, false, false, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), IDLE);
        drop(reader);
        reporter.sync("main-thread", true, false, false, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), BUSY);
        let reader = OpenOptions::new()
            .read(true)
            .share_mode(3)
            .open(&path)
            .unwrap();
        reporter.sync("main-thread", false, false, false, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), BUSY);
        drop(reader);
        reporter.sync("main-thread", false, false, false, false);
        assert_eq!(fs::read_to_string(&path).unwrap(), IDLE);
        fs::remove_dir_all(base).unwrap();
    }
}
