mod agent;
mod alt_code;
mod app_server;
mod backend;
mod child_process;
mod chrome;
mod claude;
mod completion;
mod computer_use;
mod computer_use_input;
mod computer_use_notify;
mod cursor_recovery;
mod doctor;
mod devezcode;
mod editor;
mod git_diff;
mod host_window;
mod input_hub;
mod input_log;
mod integrations;
mod language;
mod open_code;
mod output_text;
mod paste;
mod perf;
#[cfg(test)]
mod perf_bench;
mod preedit;
mod prompt_history;
mod pricing;
mod provider;
mod renderer;
mod rex_activity;
mod role_guides;
mod rollout;
mod selection;
mod state;
mod subagents;
mod syntax;
mod terminal_width;
mod terminal_graphics;
mod theme;
mod update;
mod worktree;

use std::{
    env, fs,
    future::Future,
    io::Read,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use alt_code::AltCodeKeys;
use anyhow::{Context, Result, bail};
use app_server::ServerEvent;
use arboard::{Clipboard, ImageData};
use backend::{BackendServer, IntegrationClient};
use clap::Parser;
use completion::collect_workspace_entries;
use crossterm::event::{
    Event, EventStream, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent,
    MouseEventKind,
};
use editor::Editor;
use futures_util::{FutureExt, StreamExt, future::BoxFuture};
use integrations::{McpServerInfo, PluginCatalog, PluginDetail};
use language::tr;
use paste::{BufferedText, BufferedTextTarget, ComposerInput, ComposerPasteBuffer, PasteBurst};
use preedit::{PreeditCapture, PreeditInput};
use provider::{ProviderAuthKind, ProviderAuthRequest};
use renderer::{
    Block, BlockKind, Pick, RenderMode, Renderer, SIDE_PANEL_INTEGRATIONS_CONNECTED, SelectionResult,
    SplitFocus, TerminalSession, View,
};
use serde_json::{Value, json};
use state::{
    AccountPlan, Action, AppState, DiffDisplayMode, LoginMethod, ModelInfo, SessionInfo,
    SessionPicker, SessionPickerResult, ShellDisplayMode, SkillProvider, VibeMode,
    load_model_context_windows,
};
use tokio::{
    process::Command as TokioCommand,
    sync::mpsc,
    time::{MissedTickBehavior, timeout},
};

#[derive(Parser)]
#[command(
    name = "dvz",
    version,
    about = "Stable terminal UI for Codex and Claude Agent SDK"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Resume by ID/name, or open the session picker when no value is given.
    #[arg(
        short = 'r',
        long,
        value_name = "SESSION",
        num_args = 0..=1,
        default_missing_value = "",
        conflicts_with = "continue_session"
    )]
    resume: Option<String>,

    /// Continue the most recent session in the current directory.
    #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
    continue_session: bool,

    /// Select a model from the app-server model catalog.
    #[arg(long)]
    model: Option<String>,

    /// Select a supported reasoning effort (for example high, xhigh, max).
    #[arg(long)]
    effort: Option<String>,

    /// Working directory. New threads default to the current directory.
    #[arg(long)]
    cwd: Option<PathBuf>,

    /// Codex executable used to launch `codex app-server`.
    #[arg(long, default_value = "codex")]
    codex: PathBuf,

    /// OpenCode executable used to launch `opencode acp`.
    #[arg(long, default_value = "opencode", hide = true)]
    open_code: PathBuf,

    /// Claude Code executable whose existing subscription login is reused.
    #[arg(long, default_value = "claude")]
    claude: PathBuf,

    /// Node.js executable used by the Claude Agent SDK bridge.
    #[arg(long, default_value = "node", hide = true)]
    node: PathBuf,

    /// UI theme: minimal, soft, dark, gray, softpink, or midnight.
    #[arg(long, value_name = "THEME")]
    theme: Option<String>,

    /// Renderer: fullscreen pins the composer and status line to the bottom and
    /// scrolls the transcript itself; inline hands the transcript to the
    /// terminal's own scrollback. Saved in %APPDATA%\DevezVibe\renderer.txt, or
    /// set DEVEZ_VIBE_RENDERER.
    #[arg(long, value_name = "RENDERER")]
    renderer: Option<String>,
}

#[derive(clap::Subcommand)]
enum Command {
    /// Check the local Devez Vibe installation and provider runtimes.
    Doctor,
    /// Install the latest published release from npm.
    Update,
    /// Print the Devez Vibe version.
    Version,
    /// Relay a session's Chrome MCP server to Devez Vibe's shared Chrome window.
    #[command(name = "chrome-mcp", hide = true)]
    ChromeMcp {
        /// Pipe of the dvz main process that starts the shared Chrome.
        #[arg(long)]
        launcher: Option<String>,
    },
    #[cfg(windows)]
    #[command(name = "chrome-cleanup", hide = true)]
    ChromeCleanup { browser: String },
    /// Bring the Windows pointer back when the computer helper with this process id ends.
    #[cfg(windows)]
    #[command(name = "cursor-guard", hide = true)]
    CursorGuard { helper: u32 },
}

fn main() -> Result<()> {
    rex_activity::take_resume_token();
    run_cli()
}

#[tokio::main]
async fn run_cli() -> Result<()> {
    let cli = Cli::parse();
    language::load();
    if let Some(command) = cli.command.as_ref() {
        match command {
            Command::Doctor => {
                let cwd = resolve_cwd(cli.cwd.as_deref())?;
                let healthy = doctor::run(
                    &cli.codex,
                    &cli.open_code,
                    &cli.node,
                    &cli.claude,
                    &cwd,
                )
                .await?;
                if !healthy {
                    std::process::exit(1);
                }
                return Ok(());
            }
            Command::Update => return update::run_self_update(),
            Command::Version => {
                println!("Devez Vibe v{}", update::CURRENT_VERSION);
                return Ok(());
            }
            Command::ChromeMcp { launcher } => std::process::exit(chrome::run_mcp(launcher.as_deref())),
            #[cfg(windows)]
            Command::ChromeCleanup { browser } => return Ok(chrome::finish_after_confirmation(browser)),
            #[cfg(windows)]
            Command::CursorGuard { helper } => return Ok(cursor_recovery::guard(*helper)),
        }
    }
    let selected_theme = theme::load(cli.theme.as_deref())?;
    theme::set_current(selected_theme);
    devezcode::init();
    if let Err(error) = state::migrate_legacy_vibe_settings() {
        eprintln!(
            "{}",
            tr(
                format!("이전 DevezVibe 설정을 옮기지 못했습니다: {error}"),
                format!("Couldn't move the earlier DevezVibe settings: {error}"),
            )
        );
    }
    theme::set_skin(state::read_vibe_setting(theme::SKIN_KEY).and_then(|value| theme::Skin::parse(&value)));
    let cwd = resolve_cwd(cli.cwd.as_deref())?;
    #[cfg(windows)]
    std::thread::spawn(cursor_recovery::restore_abandoned);
    // Backends register Chrome MCP servers that ask this process to start Chrome.
    if let Err(error) = chrome::serve_launcher() {
        eprintln!("{}", tr(
            format!("공유 크롬 실행기를 시작하지 못했습니다. Devez Vibe를 다시 시작하세요. {error}"),
            format!("Couldn't start the shared Chrome launcher. Restart Devez Vibe. {error}"),
        ));
    }
    let mut server =
        BackendServer::spawn(&cli.codex, &cli.open_code, &cli.node, &cli.claude, &cwd).await?;

    let result = run(&cli, &mut server).await;
    server.shutdown().await;
    // With no other Devez Vibe left, the shared Chrome window closes with this one.
    chrome::close_when_last();
    devezcode::finish();
    result
}

async fn run(cli: &Cli, server: &mut BackendServer) -> Result<()> {
    server.initialize().await?;
    let provider_config = backend::read_provider_config();
    let startup_config = read_startup_config();
    let requested_model = requested_startup_model(cli.model.as_deref(), &provider_config);
    let requested_codex = requested_model.is_some_and(is_codex_model);
    let requested_open_code = requested_model.is_some_and(open_code::is_open_code_model);
    if requested_open_code {
        // 명시한 모델이 저장된 기본값보다 우선한다. 연결 실패 시에는 아래에서 다시 선택하게 한다.
        let _ = server.start_open_code().await;
    }
    let requested_antigravity =
        requested_model.and_then(open_code::AcpAgent::of_model) == Some(open_code::AcpAgent::Antigravity);
    // Codex has to be up before the session and model lists are read: both skip their
    // Codex half while the app-server is down, so `dvz -r <gpt thread>` would resolve
    // against a Claude-only world — no GPT models to show, no GPT sessions to pick.
    let resumes_codex = cli.continue_session
        || cli
            .resume
            .as_deref()
            // An empty `--resume` opens the startup picker, which has to offer both
            // halves of the session list.
            .is_some_and(|target| target.is_empty() || server.thread_is_codex(target));
    if requested_codex || resumes_codex {
        let _ = server.start_codex().await;
    }
    let codex_unavailable_reason = server.codex_unavailable_reason().map(ToOwned::to_owned);
    let cwd = resolve_cwd(cli.cwd.as_deref())?;
    let resume_id = resolve_startup_session(cli, server, &cwd, requested_model).await?;
    let Some(resume_id) = resume_id else {
        return Ok(());
    };
    let is_resuming = !resume_id.is_empty();
    let resume_id = if is_resuming {
        server.prepare_resume_runtime(&resume_id).await?
    } else {
        resume_id
    };
    // The thread being resumed owns the runtime it was recorded under. Only a launch
    // that starts a new session falls back to the Claude-first default.
    let resumed_codex = is_resuming && server.thread_is_codex(&resume_id) && server.has_codex();
    let default_to_claude = requested_model.is_none() && !resumed_codex;
    let requested_claude = requested_model.is_some_and(claude::is_claude_model)
        || (is_resuming && claude::is_claude_thread(&resume_id));
    let fallback_to_claude = should_fallback_to_claude(server.has_codex(), requested_model);
    let mut codex_login_needed = false;
    let mut codex_account_error = None;
    let mut startup_catalog = None;
    let (account, prefer_open_code) = if requested_claude || default_to_claude || fallback_to_claude
    {
        ("Claude subscription".to_owned(), false)
    } else if requested_open_code {
        ("OpenCode".to_owned(), false)
    } else if requested_antigravity {
        ("Antigravity CLI".to_owned(), false)
    } else {
        // 계정 확인은 토큰을 갱신하지 않는다. 조회 대상이 이미 정해진 목록만 함께 읽는다.
        let (account, catalog) = tokio::join!(
            startup_account(server),
            async {
                if is_resuming {
                    Some(resume_models(server).await)
                } else if requested_codex && server.has_codex() && !server.has_open_code() {
                    Some(server.codex_model_catalog().await)
                } else {
                    None
                }
            },
        );
        startup_catalog = catalog;
        match account {
            Ok(Some(account)) => (account, false),
            // A missing or expired sign-in opens the session anyway, as Claude does,
            // so `/login` can fix it in place instead of the launch failing.
            Ok(None) => {
                codex_login_needed = true;
                ("signed out".to_owned(), false)
            }
            Err(_) if server.has_open_code() => ("OpenCode · /connect".to_owned(), true),
            // The session still opens; only the header label is unknown, and a
            // notice says which step failed instead of a bare RPC error on exit.
            Err(error) => {
                codex_account_error = Some(format!("{error:#}"));
                ("Codex".to_owned(), false)
            }
        }
    };

    // 새 세션에서는 선택한 제공자만 조회한다. 재개할 때는 기록에 여러 제공자가 있을 수 있다.
    let preview = (!is_resuming && requested_claude && state::claude_provider_enabled())
        .then(|| parse_models(&claude::model_catalog()))
        .filter(|models| requested_model.is_some_and(|requested| {
            models.iter().any(|model| model.model == requested
                && cli.effort.as_deref().is_none_or(|effort| model.supports_effort(effort)))
        }));
    let confirming_claude = preview.is_some();
    let mut models = if let Some(catalog) = startup_catalog {
        parse_models(&catalog?)
    } else if is_resuming || prefer_open_code {
        parse_models(&resume_models(server).await?)
    } else if requested_codex && server.has_codex() {
        parse_models(&server.codex_model_catalog().await?)
    } else if requested_open_code {
        parse_models(&server.open_code_model_catalog(requested_model).await.unwrap_or_default())
    } else if requested_antigravity {
        parse_models(&server.start_antigravity().await.unwrap_or_default())
    } else if let Some(preview) = preview {
        preview
    } else {
        parse_models(&server.claude_model_catalog().await)
    };
    // 표시 이름이나 이전 모델의 별칭은 제공자 접두사가 없을 수도 있다.
    if !is_resuming && requested_codex && server.has_codex()
        && requested_model.is_some_and(|query| !models.iter().any(|model| model.matches_query(query)))
    {
        models.extend(parse_models(&server.claude_model_catalog().await));
    }
    let missing_acp = requested_model.filter(|requested| {
        (requested_open_code || requested_antigravity) && !is_resuming && !models.iter().any(|model| model.matches_query(requested))
    });
    if models.is_empty() && missing_acp.is_some() {
        models = parse_models(&server.claude_model_catalog().await);
    }
    if models.is_empty() {
        bail!(tr(
            "app-server가 사용 가능한 모델을 반환하지 않았습니다.",
            "The app-server returned no available models.",
        ));
    }
    let fallback_open_code = prefer_open_code
        .then(|| {
            models
                .iter()
                .find(|model| open_code::is_open_code_model(&model.model))
                .map(|model| model.model.as_str())
        })
        .flatten();
    let preferred_claude = (default_to_claude || fallback_to_claude)
        .then(|| preferred_claude_model(&models))
        .flatten();
    let startup_model_request =
        preferred_claude.or_else(|| cli.model.as_deref().or(fallback_open_code));

    let startup_model = resolve_startup_model(
        &models,
        startup_model_request,
        cli.effort.as_deref(),
        &startup_config,
    )?;
    // 사용량과 세션 ID를 기다리지 않고 먼저 입력창을 연다.
    let mut state = AppState::new(
        String::new(),
        cwd.to_string_lossy().into_owned(),
        account,
        models,
        &startup_model.model,
        Some(&startup_model.effort),
    );
    if fallback_to_claude {
        state.push_notice(
            BlockKind::Warning,
            "Codex unavailable",
            {
                let reason = codex_unavailable_reason
                    .as_deref()
                    .unwrap_or(tr("Codex app-server가 종료되었습니다.", "The Codex app-server exited."));
                tr(
                    format!("{reason}\nClaude provider로 자동 전환했습니다."),
                    format!("{reason}\nSwitched to the Claude provider automatically."),
                )
            },
        );
    }
    // No runtime is connected until this machine has picked one, so a fresh
    // install opens the picker on the first frame rather than assuming.
    state.prompt_for_provider_if_unconnected();
    if let Some(model) = missing_acp {
        state.require_provider_choice(model);
    }
    if codex_login_needed {
        state.prompt_codex_login();
    }
    if let Some(error) = codex_account_error.as_deref() {
        state.push_notice(
            BlockKind::Warning,
            "Codex account check failed",
            codex_account_error_notice(error),
        );
    }

    let render_mode = renderer::load_render_mode(cli.renderer.as_deref())?;
    let terminal = TerminalSession::enter(render_mode)?;
    let mut renderer = Renderer::new(theme::current(), render_mode);
    renderer.clear_screen()?;
    let ui_result = async {
        // 저장된 선택으로 입력창부터 연다. 실제 목록으로 모델과 추론 수준을 검증한 뒤에만 전송한다.
        if confirming_claude {
            state.set_loading_initial_models(true);
            let loaded = await_thread(ThreadWait::Catalog(server), &mut state, &mut renderer,
                async { Ok(server.claude_model_catalog().await) }, None).await?;
            let Startup::Ready { thread_response, .. } = loaded else { return Ok(()) };
            let models = parse_models(&thread_response);
            let actual = resolve_startup_model(&models, cli.model.as_deref(), cli.effort.as_deref(), &startup_config)?;
            state.replace_models(models);
            state.select_model_and_effort(&actual.model, Some(&actual.effort));
            state.set_loading_initial_models(false);
        }
        start_session(
            server, &mut state, &mut renderer, cli, &cwd, &resume_id,
            &startup_model.model, &startup_model.effort,
        ).await
    }.await;
    let _ = renderer.finish();
    drop(terminal);
    ui_result
}

/// Outcome of the pre-session loop.
enum Startup<T> {
    Ready {
        thread_response: T,
        /// A prompt submitted while the session was still starting.
        queued: Option<String>,
    },
    /// The user quit before the session existed.
    Quit,
}

/// Waits out `thread/start` with the UI already painted, then binds the session and
/// hands off to the event loop. Split out of [`run`] so every exit path — including
/// a failed handshake — still restores the terminal.
#[allow(clippy::too_many_arguments)]
async fn start_session(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    cli: &Cli,
    cwd: &Path,
    resume_id: &str,
    requested_model_name: &str,
    requested_effort: &str,
) -> Result<()> {
    let is_resuming = !resume_id.is_empty();
    state.set_host_loading(is_resuming);
    let claude = claude_session_settings(state);
    let thread = async {
        if !is_resuming { return Ok(None); }
        let params = launch_resume_params(resume_id, cli.model.as_deref(), cli.cwd.as_ref().map(|_| cwd),
            &claude, cli.effort.as_deref());
        request_resume_thread(server, params).await.map(Some)
    };
    start_plan_read(server, state);
    let startup = await_thread(ThreadWait::Start(server), state, renderer, thread, None)
    .await?;
    let Startup::Ready {
        thread_response,
        queued,
    } = startup
    else {
        return Ok(());
    };
    let Some(LoadedSession { response: thread_response, rollout }) = thread_response else {
        state.set_host_loading(false);
        return run_after_startup(server, state, renderer, queued).await;
    };
    apply_claude_account_metadata(state, &thread_response);
    let thread = &thread_response["thread"];
    let thread_id = thread
        .get("id")
        .and_then(Value::as_str)
        .context(tr("thread 응답에 id가 없습니다.", "The thread response has no id."))?
        .to_owned();
    let actual_model = thread_response
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(requested_model_name)
        .to_owned();
    let actual_effort = thread_response
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| cli.effort.clone())
        .unwrap_or_else(|| requested_effort.to_owned());
    validate_effort(state.models(), &actual_model, Some(&actual_effort))?;
    let actual_cwd = thread_response
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or_else(|| cwd.to_str().unwrap_or("."))
        .to_owned();

    state.attach_thread(thread_id, actual_cwd, &actual_model, Some(&actual_effort));
    // A thread whose turns already moved to another runtime resumes from that
    // runtime's session, not from the id it is named after. The routing knows; the
    // thread id does not.
    state.note_resume_id(&server.resume_id(&state.thread_id));
    apply_deferred_startup_actions(server, state).await;
    state.load_history(thread, rollout.as_ref());
    state.begin_cost_restore();
    apply_resumed_token_usage(state, &thread_response, rollout.as_ref());
    state.set_host_loading(false);
    run_after_startup(server, state, renderer, queued).await
}

/// 재개할 세션의 로컬 Codex rollout. rollout의 계획은 스크립트에 직접 적힌
/// `tools.update_plan` 호출만 담으므로, 계획이 바뀔 때마다 저장한 기록이 더 늦으면 그것을 쓴다.
async fn load_resumed_rollout(server: &BackendServer, thread_id: &str) -> Option<rollout::Rollout> {
    let id = server.active_codex_thread_id(thread_id).unwrap_or_else(|| thread_id.to_owned());
    let visible = thread_id.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut rollout = rollout::load(&state::codex_home()?, &id)?;
        if let Some(record) = BackendServer::saved_plan_record(&visible) {
            state::prefer_saved_plan(&mut rollout, &record);
        }
        Some(rollout)
    }).await.ok().flatten()
}

/// The screen is live and the session is either bound or still waiting for the first
/// prompt to build it. Arms the update check, sends anything typed during startup,
/// and hands over to the event loop.
async fn run_after_startup(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    queued: Option<String>,
) -> Result<()> {
    draw(state, renderer)?;
    // Startup and subsequent waits use the same terminal input queue.
    input_hub::install();
    input_hub::query_graphics().await;
    if terminal_graphics::size().is_some() { renderer.relayout()?; }

    let (update_tx, update_rx) = mpsc::channel(1);
    tokio::spawn(async move {
        loop {
            if let Some(latest) = update::check_for_update().await
                && update_tx.send(latest).await.is_err()
            {
                break;
            }
            tokio::select! {
                _ = update_tx.closed() => break,
                _ = tokio::time::sleep(Duration::from_secs(update::CHECK_INTERVAL_SECS)) => {}
            }
        }
    });

    if let Some(text) = queued {
        draw(state, renderer)?;
        send_queued_prompt(server, state, renderer, text).await?;
    }
    match event_loop(server, state, renderer, update_rx).await {
        Err(error) if error.is::<QuitWhileConnecting>() => Ok(()),
        result => result,
    }
}

/// `/exit` while a provider was still connecting. It travels as an error only to
/// unwind the switch around the wait; [`run_after_startup`] ends it as a clean exit.
#[derive(Debug)]
struct QuitWhileConnecting;

impl std::fmt::Display for QuitWhileConnecting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("quit while connecting to a provider")
    }
}

impl std::error::Error for QuitWhileConnecting {}

/// Keeps the activity row alive while a request needed to begin a turn is waiting
/// for its acknowledgement, and takes the Esc pressed during that wait. The
/// request itself still owns the ordering; only the paint clock and the cancel
/// are allowed to advance alongside it.
async fn await_with_activity<T>(
    state: &mut AppState,
    renderer: &mut Renderer,
    request: impl Future<Output = T>,
) -> Result<T> {
    await_deferring_input(
        request,
        SHIMMER_FRAME,
        |wake| match wake {
            Wake::Tick => activity_frame(state, renderer).map(|()| None),
            // Esc here means the prompt just sent, so the cancel is recorded now and
            // leaves with the turn the moment it opens. An Esc this wait has no turn
            // to attach to — the session itself is still being built — is passed on
            // like any other key, and the wait that sends the prompt takes it.
            Wake::Input(Ok(Event::Key(key)))
                if is_wait_interrupt_key(&key) && state.note_interrupt_while_sending() =>
            {
                draw(state, renderer).map(|()| None)
            }
            Wake::Input(event) => {
                // Keys typed now land only after this wait, behind any Esc or failure
                // that puts the sent prompt back, and would be glued onto it.
                let typed = match &event {
                    Ok(Event::Key(key)) => key.code != KeyCode::Esc && key.kind != KeyEventKind::Release,
                    Ok(Event::Paste(_)) => true,
                    _ => false,
                };
                if typed {
                    state.forget_unsent_prompt();
                }
                Ok(Some(event))
            }
        },
    )
    .await
}

/// `await_with_ticks` that reads input too. Events the wake handler hands back are
/// held until the wait ends and then deferred in order; deferring them one by one
/// would put each straight back in front of the next read, starving the stream
/// (and the Esc waiting behind it).
async fn await_deferring_input<T>(
    request: impl Future<Output = T>,
    interval: Duration,
    mut on_wake: impl FnMut(Wake) -> Result<Option<input_hub::Incoming>>,
) -> Result<T> {
    let mut held = Vec::new();
    let result = await_with_ticks(request, interval, true, |wake| {
        held.extend(on_wake(wake)?);
        Ok(())
    })
    .await;
    for event in held {
        input_hub::defer(event);
    }
    result
}

/// The paint the activity row needs between a request and its answer.
fn activity_frame(state: &mut AppState, renderer: &mut Renderer) -> Result<()> {
    let tick = state.render_tick();
    if !tick.redraw && !tick.spinner_only {
        return Ok(());
    }
    let animated = (tick.animation_only || tick.spinner_only)
        && renderer.render_animation(state.animation_view())?;
    if tick.redraw && !animated {
        draw(state, renderer)?;
    }
    Ok(())
}

/// Esc alone, and only as a press: a wait is no place to guess at the other
/// meanings the event loop gives the key.
fn is_wait_interrupt_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc
        && key.modifiers.is_empty()
        && !matches!(key.kind, KeyEventKind::Release)
}

/// What woke a waiting request: the paint clock, or a key the user pressed while
/// the request was still in flight.
enum Wake {
    Tick,
    Input(input_hub::Incoming),
}

async fn await_with_ticks<T>(
    request: impl Future<Output = T>,
    interval: Duration,
    read_input: bool,
    mut on_wake: impl FnMut(Wake) -> Result<()>,
) -> Result<T> {
    let start = tokio::time::Instant::now() + interval;
    let mut ticker = tokio::time::interval_at(start, interval);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut reading_input = read_input;
    tokio::pin!(request);
    loop {
        tokio::select! {
            response = &mut request => return Ok(response),
            _ = ticker.tick() => on_wake(Wake::Tick)?,
            event = input_hub::next_event(), if reading_input => match event {
                Some(event) => on_wake(Wake::Input(event))?,
                // The terminal closed its stream; only the request can end the wait now.
                None => reading_input = false,
            },
        }
    }
}

fn pending_thread_params(state: &AppState) -> Value {
    new_thread_params(
        &state.cwd,
        Some(state.selected_model_name()),
        Some(state.service_tier()),
        // Codex accepts only `startup` or `clear` here and rejects the whole
        // request otherwise, so a session opened before the first prompt reports
        // the same source a session opened by that prompt does.
        "startup",
        state.model_verbosity(),
        state.claude_permission_mode_setting().wire(),
        state.selected_effort(),
    )
}

/// Builds the session the first thread-bound action needs, on the selected runtime.
/// Returns false when it could not be created, with the failure already on screen.
async fn open_pending_thread(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<bool> {
    let model = state.selected_model_name().to_owned();
    let params = pending_thread_params(state);
    // Building a session can take seconds — Claude starts its CLI first — so the
    // screen stays live meanwhile.
    let response =
        match await_session_request(server, state, renderer, "thread/start", params).await? {
            Some(Ok(response)) => response,
            // The input stream closed; the event loop ends on its next read.
            None => return Ok(false),
            Some(Err(error)) => {
                state.set_request_failed(tr(
                    format!("세션을 시작하지 못했습니다: {error}"),
                    format!("Couldn't start the session: {error}"),
                ));
                return Ok(false);
            }
        };
    Ok(attach_started_thread(server, state, &response, &model).await)
}

/// Puts a session that just opened behind the screen. Returns false when the
/// response names no thread, with the failure already on screen.
async fn attach_started_thread(
    server: &BackendServer,
    state: &mut AppState,
    response: &Value,
    model: &str,
) -> bool {
    apply_claude_account_metadata(state, response);
    let thread_id = response
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let cwd = response
        .get("cwd")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    let actual_model = response
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or(model)
        .to_owned();
    let (Some(thread_id), Some(cwd)) = (thread_id, cwd) else {
        state.set_request_failed(tr(
            "thread/start 응답이 올바르지 않습니다.",
            "The thread/start response is invalid.",
        ));
        return false;
    };
    let effort = response
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .unwrap_or_else(|| state.selected_effort().to_owned());
    state.attach_thread(thread_id, cwd, &actual_model, Some(&effort));
    state.note_untitled_thread();
    state.note_resume_id(&server.resume_id(&state.thread_id));
    apply_deferred_startup_actions(server, state).await;
    true
}

enum ThreadWait<'a> {
    Start(&'a BackendServer),
    Send(&'a BackendServer),
    Catalog(&'a BackendServer),
    Provider,
}

async fn await_thread<T>(
    wait: ThreadWait<'_>,
    state: &mut AppState,
    renderer: &mut Renderer,
    thread: impl Future<Output = Result<T>>,
    mut side_exit_key_guard: Option<Instant>,
) -> Result<Startup<T>> {
    let server = match wait {
        ThreadWait::Start(server) | ThreadWait::Send(server) | ThreadWait::Catalog(server) => Some(server),
        ThreadWait::Provider => None,
    };
    let mut composer_paste = ComposerPasteBuffer::new();
    let mut preedit_capture = PreeditCapture::new();
    let mut spinner_tick = tokio::time::interval(Duration::from_millis(120));
    spinner_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut queued = None;
    let mut held = (!matches!(wait, ThreadWait::Start(_))).then(Vec::new);
    let mut redraw = true;
    tokio::pin!(thread);

    loop {
        if let ThreadWait::Catalog(server) = wait {
            prepare_composer(server, state);
        }
        if redraw {
            draw(state, renderer)?;
        }
        let paste_deadline = composer_paste.flush_deadline();
        let wheel_deadline = renderer.wheel_deadline();
        let action = tokio::select! {
            thread_response = &mut thread => {
                // The buffer ends with this wait, so text still being classified
                // lands now rather than with it.
                flush_composer_paste_now(state, &mut composer_paste);
                if matches!(wait, ThreadWait::Provider) {
                    state.protect_provider_draft(holds_input(&held));
                }
                for event in held.take().into_iter().flatten() {
                    input_hub::defer(event);
                }
                return Ok(Startup::Ready {
                    thread_response: thread_response?,
                    queued,
                });
            }
            result = next_read(&mut state.reads.sessions), if server.is_some() =>
                finish_session_list(server.expect("session list"), state, result),
            account = next_read(&mut state.reads.account) => {
                apply_account(state, account);
                Action::None
            }
            event = input_hub::next_event() => {
                match event {
                    // 복원이나 턴 시작을 기다린 뒤 먼저 도착한 휴대폰 설정부터 적용한다.
                    Some(Ok(Event::Key(key)))
                        if state.is_host_enter(&key)
                            && !state.has_pending_interaction() && devezcode::command_pending() =>
                    {
                        held.get_or_insert_default().push(Ok(Event::Key(key)));
                        Action::Tick(false)
                    }
                    // 아직 turn/start 전이면 보류한 요청만 거둔다. 입력 중인 새 초안이 우선이다.
                    Some(Ok(Event::Key(key)))
                        if held.is_some() && !holds_input(&held)
                            && state.thread_pending() && state.busy
                            && is_wait_interrupt_key(&key) && state.esc_takes_back_prompt() =>
                    {
                        flush_composer_paste_now(state, &mut composer_paste);
                        state.handle_key(key)
                    }
                    Some(Ok(Event::Key(key)))
                        if held.is_some() && !holds_input(&held)
                            && is_wait_interrupt_key(&key)
                            && state.esc_takes_back_prompt()
                            && state.turn_id.is_none() && !state.thread_pending() =>
                    {
                        flush_composer_paste_now(state, &mut composer_paste);
                        Action::Tick(state.note_interrupt_while_sending())
                    }
                    // 입력을 지우거나 종료하는 데에는 연결 중인 provider가 필요 없다. 먼저 보류한
                    // 입력도 함께 거둔다. 남겨 두면 취소한 전송이 연결된 뒤에 나간다.
                    Some(Ok(Event::Key(key)))
                        if matches!(wait, ThreadWait::Provider) && state.ctrl_c_is_local(&key) =>
                    {
                        flush_composer_paste_now(state, &mut composer_paste);
                        if let Some(text) = renderer.selected_text() {
                            state.disarm_quit();
                            composer_copy_action(renderer, state, Action::Copy(text))
                        } else {
                            held.get_or_insert_default().clear();
                            state.handle_key(key)
                        }
                    }
                    Some(event)
                        if held.is_some()
                            && (holds_input(&held)
                                || waits_for_session(&event, state.has_pending_interaction())) =>
                    {
                        if let Some(held) = held.as_mut() {
                            hold_for_session(held, state, event);
                        }
                        Action::Tick(false)
                    }
                    Some(Ok(Event::Key(key)))
                        if held.is_some() && matches!(key.code, KeyCode::Enter | KeyCode::Tab) =>
                    {
                        renderer.clear_selection();
                        let host_enter = state.take_host_enter(&key);
                        let (text, passes) = if host_enter {
                            (Vec::new(), true)
                        } else {
                            let expected = state.editor.collapsed_paste_text();
                            split_session_key(
                                &mut composer_paste,
                                key,
                                expected.as_deref(),
                                Instant::now(),
                            )
                        };
                        let action = apply_composer_inputs_with_scroll(state, renderer, text);
                        // Tab picks the role the turn opens with, and a slash or shell
                        // command needs the session, so those wait for it. Any other
                        // Enter acts now — a line break, a queued prompt, or a steer
                        // that goes out once its turn has an id. Quitting does not
                        // wait for the provider still connecting.
                        let sends = !key
                            .modifiers
                            .intersects(KeyModifiers::SHIFT | KeyModifiers::CONTROL | KeyModifiers::ALT);
                        let quits = sends && key.code == KeyCode::Enter
                            && matches!(wait, ThreadWait::Provider) && state.enter_quits();
                        if !passes {
                            action
                        } else if !quits
                            && (key.code == KeyCode::Tab || matches!(wait, ThreadWait::Provider)
                                || sends && !state.enter_steers())
                        {
                            if let Some(held) = held.as_mut() {
                                if host_enter {
                                    state.host_enter_pending = true;
                                }
                                hold_for_session(held, state, Ok(Event::Key(key)));
                            }
                            action
                        } else {
                            apply_composer_inputs_with_scroll(
                                state,
                                renderer,
                                vec![ComposerInput::Key(key)],
                            )
                        }
                    }
                    Some(Ok(Event::Key(key))) if preedit_capture.claims(&key) => {
                        apply_composer_preedit_input(
                            state,
                            &mut composer_paste,
                            preedit_capture.observe(key),
                        )
                    }
                    Some(Ok(Event::Key(key))) => {
                        renderer.clear_selection();
                        if let Some(action) = handle_host_enter(state, renderer, key) {
                            action
                        } else if suppress_side_exit_key(
                            &mut side_exit_key_guard,
                            &key,
                            Instant::now(),
                        ) {
                            state.disarm_quit();
                            Action::None
                        } else if paste_clipboard_text_shortcut(
                            state,
                            &mut composer_paste,
                            &key,
                            Instant::now(),
                            None,
                        ) || (is_clipboard_image_shortcut(&key)
                            && attach_clipboard_image(state, &mut composer_paste, None))
                        {
                            Action::None
                        } else if expand_collapsed_paste_shortcut(
                            state,
                            &mut composer_paste,
                            &key,
                            Instant::now(),
                        ) {
                            Action::Tick(true)
                        } else {
                            observe_composer_key_with_scroll(
                                state,
                                renderer,
                                &mut composer_paste,
                                key,
                                Instant::now(),
                            )
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        let action = renderer_mouse_action(renderer, &mouse, |click| match click {
                            MouseClick::Pick(pick) => pick_action(state, pick),
                            MouseClick::Composer(index) => {
                                Action::Tick(state.move_composer_cursor(index))
                            }
                            MouseClick::ComposerScroll(from, delta) => {
                                Action::Tick(state.scroll_composer(from, delta))
                            }
                            MouseClick::DiffSelection(text) => {
                                Action::Tick(state.set_diff_reference(text))
                            }
                        });
                        composer_copy_action(renderer, state, action)
                    }
                    Some(Ok(Event::Paste(text))) => {
                        state.host_enter_pending = false;
                        renderer.clear_selection();
                        if composer_paste.take_discarded_paste(&text) {
                            // The shortcut already expanded the block this
                            // payload stands for.
                            Action::Tick(true)
                        } else {
                            apply_terminal_paste(state, &mut composer_paste, &text)
                        }
                    }
                    Some(Ok(Event::Resize(columns, rows))) => {
                        renderer.clear_selection();
                        renderer.set_terminal_size((columns, rows));
                        renderer.relayout()?;
                        Action::None
                    }
                    Some(Ok(_)) => Action::None,
                    Some(Err(error)) => return Err(error.into()),
                    None => return Ok(Startup::Quit),
                }
            }
            _ = wait_for_deadline(paste_deadline), if paste_deadline.is_some() => {
                Action::Tick(flush_composer_paste(state, &mut composer_paste, Instant::now()))
            }
            _ = wait_for_deadline(wheel_deadline), if wheel_deadline.is_some() => {
                Action::Tick(renderer.drain_wheel(Instant::now()))
            }
            _ = spinner_tick.tick() => {
                let mut redraw = state.tick();
                if let ThreadWait::Catalog(server) = wait
                    && state.can_prepare_mobile_turn() && devezcode::take_preparation()
                    && server.needs_thread(&state.thread_id, state.selected_model_name())
                {
                    prepare_selected_thread(server, state);
                    redraw = true;
                }
                Action::Tick(redraw)
            }
        };

        let force_paint = composer_paste.take_force_paint();
        redraw = force_paint
            || (!matches!(&action, Action::Tick(false)) && !composer_paste.is_buffering());
        let action = match action {
            // Its card is already on screen; it goes out once its turn has an id,
            // or with the session the user already picked to switch to.
            Action::Steer(text) if held.is_some() => {
                if state.has_deferred_resume() {
                    state.defer_prompt();
                } else {
                    state.defer_steer(text);
                }
                Action::None
            }
            action => action,
        };
        match hold_until_thread(state, action, &mut queued) {
            Some(Action::OpenResume) => {
                if let Some(server) = server { open_resume_picker(server, state); }
            }
            Some(action @ (Action::ShowStatus | Action::ShowUsage)) => {
                if let Some(server) = server { refresh_account(server, state).await; }
                if matches!(action, Action::ShowStatus) {
                    state.show_status();
                } else {
                    state.show_usage();
                }
            }
            Some(action) => {
                if execute_local_action(state, renderer, action)? {
                    return Ok(Startup::Quit);
                }
            }
            None => {}
        }
    }
}

/// Waits out a request the first prompt of a new session makes, with the screen
/// live (see [`await_thread`]). The inner result is the request's own answer,
/// kept apart from a failure of the screen; `None` when the input stream closed.
async fn await_session_request(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    method: &str,
    params: Value,
) -> Result<Option<Result<Value>>> {
    let mut answer = None;
    let request = async {
        answer = Some(server.request(method, params).await);
        Ok(Value::Null)
    };
    let waited = await_thread(ThreadWait::Send(server), state, renderer, request, None).await?;
    Ok(match waited {
        Startup::Ready { queued, .. } => {
            // Sends steer while a session opens (see `defer_steer`); none queue.
            debug_assert!(queued.is_none(), "a held wait queued {queued:?}");
            answer
        }
        Startup::Quit => None,
    })
}

/// The keys and clicks that act on the session rather than on the composer
/// text: cancel, quit, role and mode switches, and every key an open dialog
/// takes. They keep waiting for the session as before, and so does everything
/// after the first of them, so the event loop still sees the order they were
/// typed in. Pasting and word edits stay live, and `Enter` and `Tab` are sorted
/// where [`split_session_key`] is used.
fn waits_for_session(event: &input_hub::Incoming, interacting: bool) -> bool {
    match event {
        Ok(Event::Key(key)) if key.kind != KeyEventKind::Release => {
            let chord = key
                .modifiers
                .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER);
            let word_edit = key.modifiers == KeyModifiers::CONTROL
                && matches!(
                    key.code,
                    KeyCode::Backspace | KeyCode::Delete | KeyCode::Left | KeyCode::Right
                );
            interacting
                || matches!(key.code, KeyCode::Esc | KeyCode::BackTab | KeyCode::F(_))
                // Shifted arrows pick the model and effort the session opens on.
                || key.modifiers.contains(KeyModifiers::SHIFT)
                    && matches!(key.code, KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right)
                || chord && key.code != KeyCode::Enter && !word_edit && !is_paste_shortcut(key)
        }
        Ok(Event::Mouse(mouse)) => !matches!(
            mouse.kind,
            MouseEventKind::Moved
                | MouseEventKind::ScrollDown
                | MouseEventKind::ScrollUp
                | MouseEventKind::ScrollLeft
                | MouseEventKind::ScrollRight
        ),
        _ => false,
    }
}

/// Feeds an `Enter` or `Tab` through the paste run it may belong to. Returns
/// the text the run let go and whether the key passes on as a key — a send, a
/// line break or a role switch — rather than as a line of the paste.
fn split_session_key(
    buffer: &mut ComposerPasteBuffer,
    key: KeyEvent,
    expected_paste: Option<&str>,
    now: Instant,
) -> (Vec<ComposerInput>, bool) {
    let (keys, text): (Vec<_>, Vec<_>) = buffer
        .observe_expected(key, now, expected_paste)
        .into_iter()
        .partition(|input| matches!(input, ComposerInput::Key(_)));
    (text, !keys.is_empty())
}

/// 문자로 입력된 Alt 코드는 이미 누름으로 바뀌었다. 일반 문자의 뗌은 보관하지 않는다.
/// Whether something typed is held, so what follows has to wait behind it. A held
/// click is not: keys typed after one would stay unseen until the wait ends, and
/// their replay reads as a paste that swallows Enter.
fn holds_input(held: &Option<Vec<input_hub::Incoming>>) -> bool {
    held.iter().flatten().any(|event| !matches!(event, Ok(Event::Mouse(_))))
}

fn hold_for_session(
    held: &mut Vec<input_hub::Incoming>,
    state: &mut AppState,
    event: input_hub::Incoming,
) {
    let typed = match &event {
        Ok(Event::Key(key)) if key.kind == KeyEventKind::Release => {
            if matches!(key.code, KeyCode::Char(_)) {
                return;
            }
            false
        }
        Ok(Event::Key(key)) => key.code != KeyCode::Esc,
        Ok(Event::Paste(_)) => true,
        _ => false,
    };
    // Held keys land after a failure has put the sent prompt back, and would be
    // glued onto it.
    if typed {
        state.forget_unsent_prompt();
    }
    held.push(event);
}

/// Splits actions into what can run before the session exists and what cannot.
/// A submitted prompt is queued rather than refused; anything else that needs the
/// thread gets a notice, because sending it now would target an empty thread id.
fn hold_until_thread(
    state: &mut AppState,
    action: Action,
    queued: &mut Option<String>,
) -> Option<Action> {
    // Callers only reach here mid-wait, but gate on the session itself rather than
    // on where the call sits, so a bound thread is never held back by mistake.
    if !state.thread_pending() {
        return Some(action);
    }
    match action {
        // Local UI work, safe with or without a session.
        action @ (Action::None
        | Action::Tick(_)
        | Action::Quit
        | Action::SetTheme(_)
        | Action::PersistAutoKnowledge(_)
        | Action::PersistPromptSuggestions(_)
        | Action::PersistClaudeApi { .. }
        | Action::PersistLanguage(_)
        | Action::PersistSkin(_)
        | Action::PersistModelFavorites(_)
        | Action::Copy(_)
        | Action::CopyQuietly(_)
        | Action::Cut(_)
        | Action::RunShell(_)
        | Action::RunUpdate
        | Action::OpenUrl(_)
        | Action::OpenLinkDirectory(_)) => Some(action),
        Action::ShowStatus => Some(Action::ShowStatus),
        Action::ShowUsage => Some(Action::ShowUsage),
        Action::ScrollToBottom => Some(Action::ScrollToBottom),
        // Once a switch is owed, the prompt belongs to the session being resumed. The
        // session being started is about to be walked away from, and `prepare_resume`
        // forgets a turn id rather than interrupting it, so a turn begun here would
        // keep running with nothing watching it.
        Action::Submit(_) | Action::Steer(_) if state.has_deferred_resume() => {
            state.defer_prompt();
            None
        }
        // The composer already committed the prompt and went busy, so hold the text
        // and start the turn the moment the thread lands.
        Action::Submit(text) => {
            *queued = Some(text);
            None
        }
        // A second prompt during the same wait joins the first: there is no turn to
        // steer yet, and dropping it would lose what the user typed.
        Action::Steer(text) => {
            match queued {
                Some(queued) => {
                    queued.push_str("\n\n");
                    queued.push_str(&text);
                }
                None => *queued = Some(text),
            }
            None
        }
        // Ctrl+C reads as taking back the prompt, not as taking back the switch, so
        // an owed resume survives it.
        Action::Interrupt => {
            *queued = None;
            state.cancel_queued_prompt();
            None
        }
        // The picker is built from `thread/list`; it never reads the thread being
        // started, so there is nothing to wait for before showing it.
        Action::OpenResume => Some(Action::OpenResume),
        // These controls already update their in-memory value when clicked, and
        // the queued first prompt reads that value. Delay only the RPC persistence
        // until the thread id arrives instead of discarding the click.
        Action::SetFast(enabled) => {
            state.set_fast_mode(enabled);
            state.defer_startup_action(Action::SetFast(enabled));
            None
        }
        action @ (Action::PersistResponseDisplayMode(..)
        | Action::PersistVibeDisplayModes { .. }) => {
            state.defer_startup_action(action);
            None
        }
        // Switching away does need a bound thread, so the pick is held and replayed
        // once the session lands rather than refused.
        Action::ResumeThread(target) => {
            state.defer_resume(target);
            None
        }
        _ => {
            state.push_notice(
                BlockKind::Warning,
                "Preparing session",
                tr("세션이 준비된 뒤에 다시 실행해주세요.", "Run it again once the session is ready."),
            );
            None
        }
    }
}

/// Fills the resume picker from `thread/list`. Shared so the picker looks the same
/// whether it is opened from a live session or from a session still starting up.
fn open_resume_picker(server: &BackendServer, state: &mut AppState) {
    let params = session_list_params(Some(Path::new(&state.cwd)), None, 100, Some(state.selected_model_name()));
    state.begin_session_list();
    state.reads.sessions = Some(server.fetch_session_list(params).boxed());
}

fn finish_session_list(server: &BackendServer, state: &mut AppState, result: Result<backend::SessionPage>) -> Action {
    if !state.session_list_pending() { return Action::Tick(false); }
    state.finish_session_list(result
        .map(|page| parse_session_list(server.finish_session_list(page)))
        .map_err(|error| error.to_string()))
}

async fn resolve_startup_session(
    cli: &Cli,
    server: &BackendServer,
    cwd: &Path,
    requested_model: Option<&str>,
) -> Result<Option<String>> {
    let provider_model = requested_model.or(Some("claude:default"));
    if cli.continue_session {
        let sessions = list_sessions(server, Some(cwd), None, 1, provider_model).await?;
        let session = sessions
            .first()
            .context(tr(
                "이 작업 폴더에서 계속할 세션을 찾지 못했습니다.",
                "No session to continue was found in this working folder.",
            ))?;
        return Ok(Some(session.id.clone()));
    }

    match cli.resume.as_deref() {
        None => Ok(Some(String::new())),
        Some("") => {
            let sessions = list_sessions(server, Some(cwd), None, 100, provider_model);
            let mode = renderer::load_render_mode(cli.renderer.as_deref())?;
            choose_startup_session(sessions, cwd, mode).await
        }
        Some(target) => Ok(Some(
            resolve_session_target(server, target, Some(cwd), provider_model).await?,
        )),
    }
}

async fn choose_startup_session(
    sessions: impl Future<Output = Result<Vec<SessionInfo>>>,
    cwd: &Path,
    mode: RenderMode,
) -> Result<Option<String>> {
    let terminal = TerminalSession::enter(mode)?;
    let mut renderer = Renderer::new(theme::current(), mode);
    renderer.clear_screen()?;
    let mut picker = SessionPicker::loading(cwd.to_string_lossy().into_owned(), None);
    let mut pending = true;
    tokio::pin!(sessions);
    let editor = Editor::default();
    let mut events = EventStream::new();
    let mut paste_burst = PasteBurst::new();
    let mut preedit_capture = PreeditCapture::new();
    let mut alt_code = AltCodeKeys::default();
    let mut composer_notice = None;

    let result = loop {
        renderer.render(
            &[],
            View {
                live_blocks: Vec::new(),
                overlay: Some(picker.overlay_view()),
                cwd: String::new(),
                plan_summary: None,
                auto_collapse_plan_for_large_questions: false,
                fold_progress_groups: false,
                plan_active: false,
                plan_shimmer_phase: None,
                plan_agent: agent::AgentMode::Standard,
                busy: false,
                editor: &editor,
                composer_images: &[],
                queued_prompts: Vec::new(),
                steered_prompts: Vec::new(),
                subagents: Vec::new(),
                artifacts: Vec::new(),
                composer_highlights: Vec::new(),
                composer_placeholder: "",
                composer_preedit: "",
                welcome: None,
                suggestions: Vec::new(),
                activity: None,
                activity_model: None,
                activity_phase: 0.0,
                waiting_for_response: false,
                stream_fade_tail: 0,
                activity_effect_phase: 0.0,
                footer: "Resume a Codex session".to_owned(),
                status_line: None,
                composer_notice: composer_notice.clone(),
                composer_mode: None,
                chat_layout: false,
                shell_display_mode: ShellDisplayMode::Collapse,
                diff_display_mode: DiffDisplayMode::Collapse,
                side_panel_width: None,
                side_panel_prompts_expanded: true,
                side_panel_subagents_expanded: true,
                subagent_view: None,
                side_panel_diff: &[],
                side_panel_diff_selected: None,
                side_panel_diff_expanded: true,
                diff_reference_lines: None,
                side_panel_integrations: Vec::new(),
            },
        )?;
        let event = tokio::select! {
            result = &mut sessions, if pending => {
                pending = false;
                match result {
                    Err(error) => break Err(error),
                    Ok(rows) => {
                        if let Some(id) = picker.fill(rows) { break Ok(Some(id)); }
                        continue;
                    }
                }
            }
            event = events.next() => event,
        };
        match event {
            Some(Ok(Event::Key(key))) if preedit_capture.claims(&key) => {
                // The picker has no composer to show a preedit in.
                preedit_capture.observe(alt_code.normalize(key));
            }
            Some(Ok(Event::Key(key))) => {
                let key = alt_code.normalize(key);
                renderer.clear_selection();
                composer_notice = None;
                match picker.handle_key(paste_burst.observe(key, Instant::now())) {
                    SessionPickerResult::None => {}
                    SessionPickerResult::Cancel => break Ok(None),
                    SessionPickerResult::Select(thread_id) => break Ok(Some(thread_id)),
                }
            }
            Some(Ok(Event::Mouse(mouse))) => {
                // A row here belongs to the picker itself, and the loop is what
                // gets to end on it, so the click is read back out rather than
                // acted on inside the closure.
                let mut clicked = None;
                let action = renderer_mouse_action(&mut renderer, &mouse, |click| {
                    if let MouseClick::Pick(pick) = click {
                        clicked = Some(pick);
                        Action::Tick(true)
                    } else {
                        Action::Tick(false)
                    }
                });
                if let Action::Copy(text) = action {
                    composer_notice = Some(
                        match Clipboard::new().and_then(|mut clipboard| clipboard.set_text(&text)) {
                            Ok(()) => tr("• 클립보드에 복사했습니다", "• Copied to clipboard").to_owned(),
                            Err(error) => tr(format!("복사 실패: {error}"), format!("Copy failed: {error}")),
                        },
                    );
                }
                match clicked {
                    Some(Pick::Row(row)) => {
                        composer_notice = None;
                        match picker.click_row(row) {
                            SessionPickerResult::None => {}
                            SessionPickerResult::Cancel => break Ok(None),
                            SessionPickerResult::Select(thread_id) => break Ok(Some(thread_id)),
                        }
                    }
                    // The mark on the panel's corner leaves the list the way Esc
                    // does: no session picked, and the session that would have
                    // started without `--resume` starts instead.
                    Some(Pick::Close) => break Ok(None),
                    _ => {}
                }
            }
            Some(Ok(Event::Paste(text))) => {
                renderer.clear_selection();
                composer_notice = None;
                picker.handle_paste(&text);
            }
            Some(Ok(Event::Resize(columns, rows))) => {
                renderer.clear_selection();
                renderer.set_terminal_size((columns, rows));
                renderer.relayout()?;
            }
            Some(Ok(_)) => {}
            Some(Err(error)) => break Err(error.into()),
            None => break Ok(None),
        }
    };

    let _ = renderer.finish();
    drop(terminal);
    result
}

enum ManagementUpdate {
    Skill {
        provider: SkillProvider,
        name: String,
        path: String,
        source: Option<String>,
        enabled: bool,
        result: std::result::Result<Value, String>,
    },
    Plugin {
        provider: SkillProvider,
        id: String,
        name: String,
        enabled: bool,
        result: std::result::Result<Value, String>,
    },
    Mcp {
        provider: SkillProvider,
        name: String,
        enabled: bool,
        result: std::result::Result<Value, String>,
    },
    McpReconnect {
        provider: SkillProvider,
        result: std::result::Result<Value, String>,
    },
    McpLogin {
        name: String,
        claude: bool,
        result: std::result::Result<Value, String>,
    },
    SelfUpdate {
        result: std::result::Result<String, String>,
    },
    PromptSuggestion {
        seq: u64,
        suggestion: String,
    },
}

fn apply_management_update(state: &mut AppState, update: ManagementUpdate) {
    match update {
        ManagementUpdate::Skill {
            provider,
            name,
            path,
            source,
            enabled,
            result,
        } => match result {
            Ok(response) => {
                let effective = response
                    .get("effectiveEnabled")
                    .and_then(Value::as_bool)
                    .unwrap_or(enabled);
                state.apply_skill_enabled(
                    provider,
                    &path,
                    source.as_deref(),
                    effective,
                    Some(format!(
                        "{name} · {}",
                        if effective { "On" } else { "Off" }
                    )),
                );
            }
            Err(error) => {
                let message = tr(
                    format!("{name} · 변경 실패: {error}"),
                    format!("{name} · change failed: {error}"),
                );
                if !state.apply_skill_enabled(
                    provider,
                    &path,
                    source.as_deref(),
                    !enabled,
                    Some(message.clone()),
                ) {
                    state.push_notice(BlockKind::Error, "Skill update failed", message);
                }
            }
        },
        ManagementUpdate::Plugin {
            provider,
            id,
            name,
            enabled,
            result,
        } => match result {
            Ok(_) => {
                state.apply_plugin_enabled(
                    provider,
                    &id,
                    enabled,
                    format!(
                        "{name} · {}{}",
                        if enabled { "On" } else { "Off" },
                        if provider == SkillProvider::Claude {
                            tr(" · 새 대화부터 적용", " · applies from the next conversation")
                        } else {
                            ""
                        }
                    ),
                );
            }
            Err(error) => {
                let message = tr(
                    format!("{name} · 변경 실패: {error}"),
                    format!("{name} · change failed: {error}"),
                );
                if !state.apply_plugin_enabled(provider, &id, !enabled, message.clone()) {
                    state.push_notice(BlockKind::Error, "Plugin update failed", message);
                }
            }
        },
        ManagementUpdate::Mcp {
            provider,
            name,
            enabled,
            result,
        } => match result {
            Ok(_) => {
                state.apply_mcp_enabled(
                    provider,
                    &name,
                    enabled,
                    format!("{name} · {}", if enabled { "On" } else { "Off" }),
                );
            }
            Err(error) => {
                let message = tr(
                    format!("{name} · 변경 실패: {error}"),
                    format!("{name} · change failed: {error}"),
                );
                if !state.apply_mcp_enabled(provider, &name, !enabled, message.clone()) {
                    state.push_notice(BlockKind::Error, "MCP update failed", message);
                }
            }
        },
        ManagementUpdate::SelfUpdate { result } => state.finish_self_update(result),
        ManagementUpdate::PromptSuggestion { seq, suggestion } => {
            state.apply_prompt_suggestion(Some(seq), &suggestion)
        }
        ManagementUpdate::McpReconnect { provider, result } => match result {
            Ok(response) => {
                state.finish_mcp_reconnect(provider, &response, tr("재연결했습니다.", "Reconnected.").to_owned())
            }
            Err(error) => state.push_notice(BlockKind::Error, "MCP reconnect failed", error),
        },
        ManagementUpdate::McpLogin {
            name,
            claude,
            result,
        } => match result {
            Ok(response) => {
                if let Some(url) = response.get("authorizationUrl").and_then(Value::as_str) {
                    state.push_notice(
                        BlockKind::System,
                        "MCP login",
                        tr(
                            format!("브라우저에서 인증을 완료하세요.\n{url}"),
                            format!("Finish authenticating in the browser.\n{url}"),
                        ),
                    );
                    if let Err(error) = open_url(url) {
                        state.push_notice(
                            BlockKind::Warning,
                            "Browser open failed",
                            error.to_string(),
                        );
                    }
                } else if claude {
                    state.apply_mcp_enabled(
                        SkillProvider::Claude,
                        &name,
                        true,
                        tr(
                            format!("{name} · 로그인 연결을 다시 시도했습니다."),
                            format!("{name} · retried the sign-in connection."),
                        ),
                    );
                } else {
                    state.push_notice(
                        BlockKind::Error,
                        "MCP login failed",
                        tr(
                            "서버가 로그인 URL(authorizationUrl)을 보내지 않았습니다.\n/mcp에서 서버 상태를 확인하세요.",
                            "The server did not return a login URL (authorizationUrl).\nUse /mcp to check the server status.",
                        ),
                    );
                }
            }
            Err(error) => state.push_notice(BlockKind::Error, "MCP login failed", error),
        },
    }
}

fn focused_state_mut<'a>(
    main: &'a mut AppState,
    btw: &'a mut Option<AppState>,
    focus: SplitFocus,
) -> &'a mut AppState {
    match (focus, btw.as_mut()) {
        (SplitFocus::Btw, Some(btw)) => btw,
        _ => main,
    }
}

fn is_btw_focus_switch(key: &KeyEvent) -> bool {
    matches!(key.code, KeyCode::BackTab | KeyCode::Tab)
        && key.modifiers == KeyModifiers::SHIFT
        && matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn btw_focus_after_key(
    btw_open: bool,
    focus: SplitFocus,
    key: &KeyEvent,
) -> Option<SplitFocus> {
    (btw_open && is_btw_focus_switch(key)).then(|| focus.toggled())
}

fn event_thread_id(params: &Value) -> Option<&str> {
    params
        .get("threadId")
        .and_then(Value::as_str)
        .or_else(|| params.pointer("/turn/threadId").and_then(Value::as_str))
}

/// Claude names its session with or without the `claude:` prefix by the time an
/// event reaches the host, so thread ids compare by their raw form.
fn same_thread(left: &str, right: &str) -> bool {
    claude::raw_thread_id(left) == claude::raw_thread_id(right)
}

/// The refusal for a Claude request whose session isn't on screen: approvals
/// decline, a question is cancelled, anything else is an error.
fn declined_foreign_request(id: Value, method: &str) -> Action {
    match method {
        "item/tool/requestUserInput" => Action::RpcResponse {
            id,
            result: json!({ "answers": {}, "cancelled": true }),
        },
        "item/commandExecution/requestApproval"
        | "item/fileChange/requestApproval"
        | "item/permissions/requestApproval" => Action::RpcResponse {
            id,
            result: json!({ "decision": "decline" }),
        },
        _ => Action::RpcError {
            id,
            message: "화면에 없는 세션의 요청입니다.".to_owned(),
        },
    }
}

fn collapse_main_plan_for_btw(state: &mut AppState) -> Option<bool> {
    let expanded = state.plan_summary_expanded();
    state.set_plan_summary_expanded(false);
    expanded
}

fn restore_main_plan_after_btw(state: &mut AppState, expanded: &mut Option<bool>) {
    if let Some(expanded) = expanded.take() {
        state.set_plan_summary_expanded(expanded);
    }
}

fn draw_conversations(
    main: &mut AppState,
    btw: &mut Option<AppState>,
    focus: SplitFocus,
    renderer: &mut Renderer,
) -> Result<()> {
    let Some(btw) = btw.as_mut() else {
        return draw(main, renderer);
    };
    sync_host_state(main, renderer);
    sync_phone_view(main, renderer);
    sync_phone_view(btw, renderer);
    let main_discarded = main.take_discarded_prompt_ids();
    let btw_discarded = btw.take_discarded_prompt_ids();
    renderer.remove_history_blocks(&main_discarded)?;
    renderer.remove_split_history_blocks(&btw_discarded);
    let main_committed = main.drain_committed();
    let btw_committed = btw.drain_committed();
    let main_view = main.view();
    devezcode::publish_chat(main, &main_committed, &main_discarded, &main_view.live_blocks);
    let result = renderer.render_split(
        &main_committed,
        main_view,
        &btw_committed,
        btw.view(),
        focus,
    );
    if result.is_ok() {
        main.note_response_frame_rendered(&main_committed);
        btw.note_response_frame_rendered(&btw_committed);
    }
    result
}

fn note_turn_prompt(state: &AppState, text: &str, params: &mut Value) {
    if state.is_claude_restart(text) {
        params["claudeCrashRestart"] = json!(true);
    } else {
        devezcode::note_prompt(text);
    }
}

async fn start_split_turn(
    server: &BackendServer,
    state: &mut AppState,
    text: String,
    provider_handoff: Option<Value>,
) {
    let model = state.selected_model_name().to_owned();
    let effort = state.selected_effort().to_owned();
    state.note_pending_turn_model(&model);
    state.note_pending_turn_effort(&effort);
    let Some(input) = state.checked_turn_input(text.clone(), false) else { return };
    let agent_mode = state.open_turn_agent();
    let mut params = json!({
        "threadId": state.thread_id,
        "input": input,
        "model": model,
        "serviceTier": state.service_tier(),
        "permissions": state.permission_profile(),
        "additionalContext": turn_additional_context(agent_mode, state.knowledge_context())
    });
    note_turn_prompt(state, &text, &mut params);
    if !effort.is_empty() {
        params["effort"] = json!(effort);
    }
    if state.ultracode_active() {
        params["ultracode"] = json!(true);
    }
    if let Some(mode) = state.claude_permission_mode() {
        params["claudePermissionMode"] = json!(mode.wire());
    }
    if let Some(provider_handoff) = provider_handoff {
        params["providerHandoff"] = provider_handoff;
    }
    if let Some(policy) = agent_mode.tool_policy() {
        params["toolPolicy"] = policy;
    }
    if let Err(error) = server.request("turn/start", params).await {
        state.set_request_failed(error.to_string());
    }
}

async fn open_btw(
    server: &mut BackendServer,
    main: &mut AppState,
    prompt: Option<String>,
) -> Option<AppState> {
    let response = server
        .request(
            "thread/fork",
            thread_fork_params(main, None, true),
        )
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            main.push_notice(BlockKind::Error, "BTW start failed", error.to_string());
            return None;
        }
    };
    let Some(thread_id) = response
        .get("thread")
        .and_then(|thread| thread.get("id"))
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
    else {
        main.push_notice(
            BlockKind::Error,
            "BTW start failed",
            tr(
                "thread/fork 응답에 thread ID가 없습니다.",
                "The thread/fork response did not include a thread ID.",
            ),
        );
        return None;
    };
    let cwd = response
        .get("cwd")
        .and_then(Value::as_str)
        .unwrap_or(&main.cwd)
        .to_owned();
    let model = main.selected_model_name().to_owned();
    let effort = main.selected_effort().to_owned();
    let mut btw = main.forked_side_state(thread_id, cwd, &model, Some(&effort));
    if let Some(prompt) = prompt {
        btw.begin_side_prompt(prompt.clone());
        start_split_turn(server, &mut btw, prompt, None).await;
    }
    Some(btw)
}

async fn close_btw(
    server: &mut BackendServer,
    btw: &mut Option<AppState>,
    renderer: &mut Renderer,
) {
    let Some(btw) = btw.take() else {
        return;
    };
    if let Some(turn_id) = btw.turn_id {
        let _ = server
            .request(
                "turn/interrupt",
                json!({ "threadId": btw.thread_id, "turnId": turn_id }),
            )
            .await;
    }
    let _ = server
        .request("thread/unsubscribe", json!({ "threadId": btw.thread_id }))
        .await;
    renderer.end_split();
}

async fn execute_split_conversation_action(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    management_tx: &mpsc::UnboundedSender<ManagementUpdate>,
    action: Action,
    provider_handoff: Option<Value>,
) -> Result<bool> {
    match action {
        Action::Submit(text) => {
            renderer.scroll_to_bottom();
            start_split_turn(server, state, text, provider_handoff).await;
            Ok(false)
        }
        Action::Steer(text) => {
            let Some(turn_id) = state.turn_id.clone() else {
                // The prompt before this one is still opening its turn; this one
                // steers it once that turn has an id.
                state.defer_steer(text);
                return Ok(false);
            };
            let Some(input) = state.checked_turn_input(text.clone(), true) else { return Ok(false) };
            if !steer_turn(server, state, turn_id, &text, input).await {
                state.restore_unsent_steer();
            }
            Ok(false)
        }
        Action::Interrupt => {
            interrupt_turn(server, state).await;
            Ok(false)
        }
        Action::RunShell(command) => {
            let action = run_local_shell(state, renderer, command).await?;
            Box::pin(execute_split_conversation_action(server, state, renderer, management_tx, action, None)).await
        }
        // A split screen paints both panes together; the single-pane draw that
        // shows the wait label would push this pane's blocks into the main one.
        action => run_action(server, state, renderer, management_tx, action).await,
    }
}

fn prepare_composer(server: &BackendServer, state: &mut AppState) {
    if let Some((thread, model)) = &state.preparing_model
        && (thread != &state.thread_id || model != state.selected_model_name() || state.busy)
    {
        if !state.busy {
            server.discard_prepared_thread(model);
        }
        state.preparing_model = None;
    }
    if state.preparing_model.is_none() && state.can_prepare_thread()
        && server.needs_thread(&state.thread_id, state.selected_model_name())
    {
        prepare_selected_thread(server, state);
    }
}

fn prepare_selected_thread(server: &BackendServer, state: &mut AppState) {
    server.prepare_thread(&state.thread_id, pending_thread_params(state));
    state.preparing_model = Some((state.thread_id.clone(), state.selected_model_name().to_owned()));
}

async fn event_loop(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    update_rx: mpsc::Receiver<String>,
) -> Result<()> {
    let mut update_rx = Some(update_rx);
    let mut composer_paste = ComposerPasteBuffer::new();
    let mut rex_composer_paint_at = None;
    let mut preedit_capture = PreeditCapture::new();
    let mut activity_tick = tokio::time::interval(Duration::from_millis(80));
    activity_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut shimmer_tick = tokio::time::interval(SHIMMER_FRAME);
    shimmer_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    // When an unseen terminal paints the streamed text it is holding back.
    let mut unseen_paint_at: Option<Instant> = None;
    // Streamed text is revealed here rather than when a delta lands, so the pace
    // follows a clock of its own instead of the provider's arrival jitter.
    let _timer_resolution = TimerResolution::raise();
    let mut stream_tick = tokio::time::interval(STREAM_FRAME);
    stream_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut last_stream_reveal = Instant::now();
    let mut stream_tick_armed = false;
    let mut handoff_to_save: Option<String> = None;
    let mut notification_redraw = false;
    // The Codex guess still running and the turn it answers; a newer turn or
    // thread kills it rather than leaving it to finish and be thrown away.
    let mut prompt_suggestion_run: Option<(u64, tokio::task::JoinHandle<()>)> = None;
    let mut resize = ResizeTracker::new(renderer.terminal_size());
    let (workspace_tx, mut workspace_rx) = mpsc::channel(1);
    let (management_tx, mut management_rx) = mpsc::unbounded_channel();
    let mut cost_restore_rx = None;
    let mut indexed_cwd = None;
    let mut integration_key = None;
    let mut integration_rx = None;
    let mut skills_key = None;
    let mut skills_rx = None;
    let mut side_exit_key_guard = None;
    let mut btw_state = None;
    let mut btw_parent_plan_expanded = None;
    let mut split_focus = SplitFocus::Btw;
    draw(state, renderer)?;

    loop {
        server.prepare_picker(state.picker_preparation());
        if !state.host_loading() { prepare_composer(server, state); }
        if let Some(thread_id) = state.take_cost_restore() {
            cost_restore_rx = Some(start_cost_restore(thread_id));
        }
        let mut steered = send_early_steers(server, state).await;
        if let Some(btw) = btw_state.as_mut() {
            steered |= send_early_steers(server, btw).await;
        }
        if steered {
            draw_conversations(state, &mut btw_state, split_focus, renderer)?;
        }
        start_background_reads(server, state, true);
        if let Some(side) = btw_state.as_mut() {
            start_background_reads(server, side, false);
        }
        // A session picked while the previous one was still starting is switched to
        // here. The event loop is the only place that can drive it: the wait it was
        // requested from cannot resume out of itself without recursing into another
        // wait, whereas this loop just comes back around.
        if let Some(deferred) = state.take_deferred_resume() {
            close_btw(server, &mut btw_state, renderer).await;
            restore_main_plan_after_btw(state, &mut btw_parent_plan_expanded);
            split_focus = SplitFocus::Main;
            let should_quit = execute_action(
                server,
                state,
                renderer,
                &management_tx,
                Action::ResumeThread(deferred.target),
            )
            .await?;
            if should_quit {
                break;
            }
            // Sent after the switch settles, so it lands on the session now bound. A
            // failed resume rolls back to the one on screen, which is still the right
            // place for it.
            if let Some(text) = state.start_deferred_prompts(deferred.prompts) {
                draw(state, renderer)?;
                send_queued_prompt(server, state, renderer, text).await?;
            }
            draw(state, renderer)?;
            continue;
        }
        if SIDE_PANEL_INTEGRATIONS_CONNECTED {
            let current_integration_key = (
                state.thread_id.clone(),
                state.cwd.clone(),
                state.selected_model_name().to_owned(),
            );
            if integration_key.as_ref() != Some(&current_integration_key) {
                integration_key = Some(current_integration_key);
                integration_rx = Some(start_integration_refresh(server, state));
            }
        }
        // The side panel stays disconnected, but `@` and `$` completion still
        // need the selected provider's own skill list on every cwd/model change.
        let current_skills_key = (state.cwd.clone(), state.selected_model_name().to_owned());
        if skills_key.as_ref() != Some(&current_skills_key) {
            skills_key = Some(current_skills_key);
            skills_rx = Some(start_skills_refresh(server, state).await);
        }
        if indexed_cwd.as_deref() != Some(state.cwd.as_str()) {
            let cwd = state.cwd.clone();
            indexed_cwd = Some(cwd.clone());
            let tx = workspace_tx.clone();
            tokio::spawn(async move {
                let root = PathBuf::from(&cwd);
                let entries = tokio::task::spawn_blocking(move || collect_workspace_entries(&root))
                    .await
                    .unwrap_or_default();
                let _ = tx.send((cwd, entries)).await;
            });
        }
        let mut connection_closed = false;
        let mut animation_tick = false;
        let mut spinner_tick = false;
        // Set when an edit took a selection. Paste batching holds the screen still
        // while keys arrive in a burst, but text vanishing from the prompt has to
        // be seen at once — otherwise the selection looks untouched until the next
        // unrelated event flushes the batch.
        let mut selection_edited = false;
        let mut action_focus = split_focus;
        let paste_deadline = composer_paste.flush_deadline();
        let wheel_deadline = renderer.wheel_deadline();
        let stream_active = state.stream_tick_needed()
            || btw_state.as_ref().is_some_and(AppState::stream_tick_needed);
        // A clock that comes back starts a full period out, so its first pass is
        // sized like any other instead of by the whole idle stretch before it.
        if stream_active && !stream_tick_armed {
            stream_tick.reset();
            last_stream_reveal = Instant::now();
        }
        stream_tick_armed = stream_active;
        let unseen = renderer.unseen(state.phone_view());
        // Motion goes on at the ordinary tick while unseen: stopping it saved next to
        // nothing and showed a frozen frame each time DevezCode switched rooms. A phone
        // moves these parts by itself, and every extra frame would be sent to it.
        let shimmer_active = !unseen
            && !state.phone_view()
            && (state.smooth_motion() || btw_state.as_ref().is_some_and(AppState::smooth_motion));
        let action = tokio::select! {
            terminal_event = input_hub::next_event() => {
                let pill = task_pill_input(
                    focused_state_mut(state, &mut btw_state, split_focus),
                    renderer,
                    split_focus,
                    &terminal_event,
                );
                match terminal_event {
                    // 하단 작업 알약을 고른 동안 알약 키는 다른 처리보다 먼저 알약이 받는다.
                    _ if pill.is_some() => {
                        if let Some(Ok(Event::Key(key))) = terminal_event {
                            input_log::record(|| {
                                format!(
                                    "task pill key {:?} mods={:?} kind={:?}",
                                    key.code, key.modifiers, key.kind
                                )
                            });
                        }
                        pill.unwrap_or(Action::None)
                    }
                    Some(Ok(Event::Key(key))) if preedit_capture.claims(&key) => {
                        let input_state = focused_state_mut(state, &mut btw_state, split_focus);
                        apply_composer_preedit_input(
                            input_state,
                            &mut composer_paste,
                            preedit_capture.observe(key),
                        )
                    }
                    Some(Ok(Event::Key(key))) => {
                        if input_log::enabled() {
                            let selection = renderer.composer_selection_range();
                            let select_all = renderer.composer_select_all_active();
                            let text = focused_state_mut(state, &mut btw_state, split_focus)
                                .editor
                                .text();
                            input_log::record(|| {
                                format!(
                                    "key {:?} mods={:?} kind={:?} select_all={select_all} \
                                     selection={selection:?} composer={text:?}",
                                    key.code, key.modifiers, key.kind
                                )
                            });
                        }
                        let has_btw = btw_state.is_some();
                        let input_state = focused_state_mut(state, &mut btw_state, split_focus);
                        if renderer.is_rex_ios()
                            && key.kind != KeyEventKind::Release
                            && key.modifiers.is_empty()
                            && matches!(key.code, KeyCode::Backspace | KeyCode::Char('\u{8}'))
                            && !input_state.has_pending_interaction()
                            && !input_state.editor.is_empty()
                            && renderer.composer_selection_range().is_none()
                        {
                            // Rex replaces marked text with backspaces followed by new characters.
                            rex_composer_paint_at.get_or_insert(Instant::now() + Duration::from_millis(55));
                        }
                        // 설정과 질문이 별도로 온다. 조합 프레임을 다 읽은 뒤 설정을 먼저
                        // 적용하고 같은 Enter를 뒤따르는 입력보다 앞에 돌려놓는다.
                        if (!has_btw || split_focus == SplitFocus::Main)
                            && input_state.is_host_enter(&key)
                            && let Some(action) = take_phone_action(server, input_state, renderer)
                        {
                            input_hub::defer_front(Ok(Event::Key(key)));
                            action
                        } else if let Some(action) = handle_host_enter(input_state, renderer, key) {
                            action
                        } else if let Some(next_focus) =
                            btw_focus_after_key(has_btw, split_focus, &key)
                        {
                            flush_composer_paste(input_state, &mut composer_paste, Instant::now());
                            split_focus = next_focus;
                            renderer.clear_selection();
                            Action::Tick(true)
                        } else {
                            let paste_selection = composer_replace_range(renderer, input_state);
                            if suppress_side_exit_key(
                                &mut side_exit_key_guard,
                                &key,
                                Instant::now(),
                            ) {
                                input_state.disarm_quit();
                                renderer.clear_selection();
                                Action::None
                            } else if paste_clipboard_text_shortcut(
                                input_state,
                                &mut composer_paste,
                                &key,
                                Instant::now(),
                                paste_selection.clone(),
                            ) || (is_clipboard_image_shortcut(&key)
                                && attach_clipboard_image(input_state, &mut composer_paste, paste_selection))
                            {
                                renderer.clear_selection();
                                Action::None
                            } else if expand_collapsed_paste_shortcut(
                                input_state,
                                &mut composer_paste,
                                &key,
                                Instant::now(),
                            ) {
                                renderer.clear_selection();
                                Action::Tick(true)
                            } else if is_selection_delete_key(&key)
                                && let Some(range) = composer_replace_range(renderer, input_state)
                                && input_state.delete_composer_selection(range)
                            {
                                // The drag selected composer text, so the key takes the
                                // selection rather than the character at the cursor.
                                if is_ctrl_backspace_key(&key) {
                                    input_state.begin_ctrl_backspace_repeat();
                                }
                                renderer.clear_selection();
                                selection_edited = true;
                                Action::Tick(true)
                            } else if is_cut_shortcut(&key)
                                && let Some(range) = composer_replace_range(renderer, input_state)
                                && let Some(text) = input_state.copy_composer_text(range.clone())
                                && input_state.delete_composer_selection(range)
                            {
                                // The text reaches the clipboard first, so a cut that
                                // the delete somehow refuses leaves the prompt intact.
                                renderer.clear_selection();
                                selection_edited = true;
                                Action::Cut(text)
                            } else if is_selection_replace_key(&key)
                                && let Some(range) = composer_replace_range(renderer, input_state)
                                && input_state.delete_composer_selection(range)
                            {
                                // Typing over a selection replaces it, so the character
                                // is inserted where the selected text used to be. Text
                                // an IME commits arrives as these same keys, so a
                                // syllable typed over the selection replaces it too.
                                input_log::record(|| {
                                    format!("  replaced selection for {:?}", key.code)
                                });
                                renderer.clear_selection();
                                selection_edited = true;
                                let action = observe_composer_key_with_scroll(
                                    input_state,
                                    renderer,
                                    &mut composer_paste,
                                    key,
                                    Instant::now(),
                                );
                                // The batch would otherwise hold this character
                                // until the next event, leaving an empty prompt on
                                // screen where the replacement should already be.
                                flush_composer_paste_now(input_state, &mut composer_paste);
                                match action {
                                    Action::Tick(false) => Action::Tick(true),
                                    action => action,
                                }
                            } else if key.code == KeyCode::Char('c')
                                && key.modifiers.contains(KeyModifiers::CONTROL)
                            {
                                if let Some(text) = renderer.selected_text() {
                                    // This Ctrl+C is a copy, so it neither arms nor
                                    // spends the quit. The selection stays so it can be
                                    // copied again or typed over.
                                    input_state.disarm_quit();
                                    composer_copy_action(renderer, input_state, Action::Copy(text))
                                } else {
                                    // Typing means the drag is over and its highlight is
                                    // stale, so it goes before the key is acted on. A
                                    // release is the tail of a press that was already
                                    // acted on, and terminals that report it must not
                                    // undo the selection that press just made.
                                    let cleared = key.kind != KeyEventKind::Release
                                        && renderer.clear_selection();
                                    let action = observe_composer_key_with_scroll(
                                        input_state,
                                        renderer,
                                        &mut composer_paste,
                                        key,
                                        Instant::now(),
                                    );
                                    match action {
                                        Action::Tick(false) if cleared => Action::Tick(true),
                                        action => action,
                                    }
                                }
                            } else {
                                // Typing means the drag is over and its highlight is
                                // stale, so it goes before the key is acted on. A
                                // release is the tail of a press that was already acted
                                // on, and terminals that report it must not undo the
                                // selection that press just made.
                                let cleared =
                                    key.kind != KeyEventKind::Release && renderer.clear_selection();
                                let action = observe_composer_key_with_scroll(
                                    input_state,
                                    renderer,
                                    &mut composer_paste,
                                    key,
                                    Instant::now(),
                                );
                                match action {
                                    Action::Tick(false) if cleared => Action::Tick(true),
                                    action => action,
                                }
                            }
                        }
                    }
                    Some(Ok(Event::Mouse(mouse))) => {
                        let input_state = focused_state_mut(state, &mut btw_state, split_focus);
                        // Clicking or scrolling is input as well, so a Ctrl+C armed
                        // before it must not be spent by the Ctrl+C after it.
                        input_state.disarm_quit();
                        let action = renderer_mouse_action(renderer, &mouse, |click| match click {
                            MouseClick::Pick(pick) => pick_action(input_state, pick),
                            MouseClick::Composer(index) => {
                                Action::Tick(input_state.move_composer_cursor(index))
                            }
                            MouseClick::ComposerScroll(from, delta) => {
                                Action::Tick(input_state.scroll_composer(from, delta))
                            }
                            MouseClick::DiffSelection(text) => {
                                Action::Tick(input_state.set_diff_reference(text))
                            }
                        });
                        composer_copy_action(renderer, input_state, action)
                    }
                    Some(Ok(Event::Paste(text))) => {
                        let input_state = focused_state_mut(state, &mut btw_state, split_focus);
                        input_state.host_enter_pending = false;
                        if input_log::enabled() {
                            let select_all = renderer.composer_select_all_active();
                            let selection = renderer.composer_selection_range();
                            let composer = input_state.editor.text();
                            input_log::record(|| {
                                format!(
                                    "paste {text:?} select_all={select_all} \
                                     selection={selection:?} composer={composer:?}"
                                )
                            });
                        }
                        // A paste replaces the selection the way typing does. Text an
                        // IME commits can reach the composer this way too, and it is
                        // the replacement the user typed, so it takes the same path.
                        if let Some(range) = composer_replace_range(renderer, input_state) {
                            input_state.delete_composer_selection(range);
                            selection_edited = true;
                            input_log::record(|| "  replaced selection for paste".to_owned());
                        }
                        renderer.clear_selection();
                        if composer_paste.take_discarded_paste(&text) {
                            // The shortcut already expanded the block this
                            // payload stands for.
                            Action::Tick(true)
                        } else {
                            apply_terminal_paste(input_state, &mut composer_paste, &text)
                        }
                    }
                    Some(Ok(Event::Resize(columns, rows))) => {
                        renderer.clear_selection();
                        renderer.set_terminal_size((columns, rows));
                        resize.observe_announced((columns, rows));
                        // The relayout lands on the settle tick, not here.
                        Action::Tick(false)
                    }
                    Some(Ok(_)) => Action::None,
                    Some(Err(error)) => {
                        state.push_notice(BlockKind::Error, "Terminal input error", error.to_string());
                        Action::Quit
                    }
                    None => Action::Quit,
                }
            }
            server_event = server.next_event() => {
                match server_event {
                    Some(ServerEvent::Notification { method, params }) => {
                        let target_is_btw = btw_state.as_ref().is_some_and(|btw| {
                            event_thread_id(&params) == Some(btw.thread_id.as_str())
                        });
                        action_focus = if target_is_btw {
                            SplitFocus::Btw
                        } else {
                            SplitFocus::Main
                        };
                        // The bridge serves the side conversation too.
                        if method == "claude/bridge/closed"
                            && let Some(btw) = btw_state.as_mut()
                        {
                            btw.handle_notification(&method, &params);
                        }
                        let target = focused_state_mut(state, &mut btw_state, action_focus);
                        if let Some(action) = target.reject_unanswered_question(&method, &params) {
                            action
                        } else {
                            target.handle_notification(&method, &params);
                            // 턴 도중 종료돼도 재개 때 마지막 계획이 돌아오도록 바뀔 때마다 남긴다.
                            if method == "turn/plan/updated"
                                && !target_is_btw
                                && let Some(record) = target.plan_record()
                            {
                                server.persist_plan_record(&target.thread_id, &record);
                            }
                            // 알림 상태는 바로 반영하고, 연속된 알림은 다음 화면 틱에서 함께 그린다.
                            notification_redraw |= !is_paced_text_delta(&method);
                            if method == "turn/completed" && !target_is_btw {
                                handoff_to_save = Some(target.thread_id.clone());
                            }
                            if matches!(
                                method.as_str(),
                                "mcpServer/oauthLogin/completed" | "mcpServer/startupStatus/updated"
                            ) {
                                integration_key = None;
                            }
                            // Claude-only hand-off: this notification carries the SDK's
                            // fresh account usage at the end of every turn, and the host
                            // has no statusLine hook for us to ride on. Codex limits
                            // arrive through `account/rateLimits/read` on another schema
                            // and never reach here.
                            if method == "claude/account/updated" {
                                devezcode::publish_claude_rate_limits(
                                    params.get("usage").filter(|value| !value.is_null()),
                                );
                            }
                            let interrupt_after_start = method == "turn/started"
                                && target.take_pending_interrupt().is_some();

                            if interrupt_after_start {
                                Action::Interrupt
                            } else if method == "turn/completed"
                                // A runtime that compacts without running a turn ends
                                // the wait here, so the queue drains from here too.
                                || (method == "thread/compacted" && !target.host_turn_busy())
                            {
                                target
                                    .take_queued_prompt()
                                    .map(|queued| target.start_queued_prompt(queued))
                                    .unwrap_or(Action::Tick(false))
                            } else if method == "skills/changed" {
                                Action::RefreshSkills
                            } else {
                                Action::Tick(false)
                            }
                        }
                    }
                    Some(ServerEvent::Request { id, method, params }) => {
                        let request_thread = event_thread_id(&params);
                        let target_is_btw = btw_state.as_ref().is_some_and(|btw| {
                            request_thread.is_some_and(|thread| same_thread(thread, &btw.thread_id))
                        });
                        action_focus = if target_is_btw {
                            SplitFocus::Btw
                        } else {
                            SplitFocus::Main
                        };
                        if !target_is_btw
                            && claude::is_claude_request_id(&id)
                            && let Some(thread) = request_thread
                            && !state.thread_id.is_empty()
                            && !same_thread(thread, &state.thread_id)
                        {
                            // A busy session the user left behind: its card would
                            // land on a conversation it has nothing to do with.
                            state.push_notice(
                                BlockKind::Warning,
                                "Request declined",
                                tr(
                                    format!("현재 화면에 없는 Claude 세션({thread})의 요청을 거절했습니다."),
                                    format!("Declined a request from Claude session {thread}, which isn't on screen."),
                                ),
                            );
                            declined_foreign_request(id, &method)
                        } else {
                            focused_state_mut(state, &mut btw_state, action_focus)
                                .begin_server_request(id, &method, &params)
                        }
                    }
                    Some(ServerEvent::ProtocolWarning(message)) => {
                        state.push_notice(BlockKind::Warning, "Protocol warning", message);
                        Action::None
                    }
                    Some(ServerEvent::ProviderUnavailable { provider, message }) => {
                        if provider == "Codex" {
                            if let Some(btw) = btw_state.as_mut() {
                                btw.fallback_from_codex(message.clone());
                            }
                            state.fallback_from_codex(message);
                        } else {
                            state.push_notice(
                                BlockKind::Warning,
                                format!("{provider} unavailable"),
                                message,
                            );
                        }
                        Action::None
                    }
                    Some(ServerEvent::Closed(message)) => {
                        state.push_notice(BlockKind::Error, "Connection closed", message);
                        connection_closed = true;
                        Action::None
                    }
                    None => {
                        connection_closed = true;
                        Action::None
                    }
                }
            }
            Some(latest) = recv_update(&mut update_rx) => {
                state.push_update_available(&latest);
                Action::None
            }
            update = state.reads.next() => {
                action_focus = SplitFocus::Main;
                apply_background_read(server, state, update)
            }
            update = async {
                match btw_state.as_mut() {
                    Some(side) => side.reads.next().await,
                    None => std::future::pending().await,
                }
            } => {
                action_focus = SplitFocus::Btw;
                apply_background_read(server, btw_state.as_mut().expect("side read"), update)
            }
            Some(restored) = recv_cost_restore(&mut cost_restore_rx) => {
                state.apply_restored_cost(&restored.thread_id, restored.ledger);
                Action::None
            }
            Some(catalog) = recv_integrations(&mut integration_rx) => {
                if let Err(error) = apply_integrations(state, catalog) {
                    state.push_notice(BlockKind::Warning, "Integrations lookup failed", error.to_string());
                }
                Action::None
            }
            Some((model, result)) = recv_skills(&mut skills_rx) => {
                if let Ok(response) = result {
                    state.update_skills_for_model(&model, &response);
                }
                Action::None
            }
            Some((cwd, entries)) = workspace_rx.recv() => {
                if state.cwd == cwd {
                    state.update_workspace_entries(entries);
                }
                Action::None
            }
            Some(update) = management_rx.recv() => {
                apply_management_update(state, update);
                Action::None
            }
            _ = wait_for_deadline(paste_deadline), if paste_deadline.is_some() => {
                let input_state = focused_state_mut(state, &mut btw_state, split_focus);
                Action::Tick(flush_composer_paste(input_state, &mut composer_paste, Instant::now()))
            }
            _ = wait_for_deadline(wheel_deadline), if wheel_deadline.is_some() => {
                Action::Tick(renderer.drain_wheel(Instant::now()))
            }
            _ = wait_for_deadline(rex_composer_paint_at), if rex_composer_paint_at.is_some() => {
                rex_composer_paint_at = None;
                Action::Tick(true)
            }
            _ = stream_tick.tick(), if stream_active => {
                // Measured, not assumed: a repaint can overrun the interval and the
                // runtime drops the ticks it missed, so the reveal is sized by the
                // time that actually passed.
                let now = Instant::now();
                let elapsed = now.duration_since(last_stream_reveal);
                last_stream_reveal = now;
                let main_reveal = state.drain_stream_text(elapsed);
                let btw_reveal = btw_state
                    .as_mut()
                    .map(|btw| btw.drain_stream_text(elapsed));
                perf::record_reveal(elapsed, main_reveal.clusters, main_reveal.backlog);
                let revealed = main_reveal.changed()
                    || btw_reveal.as_ref().is_some_and(|reveal| reveal.changed());
                if revealed {
                    animation_tick = false;
                }
                // A completion held behind paced text is applied by the reveal, so
                // the queue `turn/completed` would have drained is drained here.
                let queued = if main_reveal.released {
                    action_focus = SplitFocus::Main;
                    state
                        .take_queued_prompt()
                        .map(|queued| state.start_queued_prompt(queued))
                } else if btw_reveal.as_ref().is_some_and(|reveal| reveal.released) {
                    action_focus = SplitFocus::Btw;
                    btw_state.as_mut().and_then(|btw| {
                        btw.take_queued_prompt()
                            .map(|queued| btw.start_queued_prompt(queued))
                    })
                } else {
                    None
                };
                // The text keeps its pace out of sight, but is painted in batches.
                // A release is painted at once: the handoff is saved from that frame.
                let released = main_reveal.released
                    || btw_reveal.as_ref().is_some_and(|reveal| reveal.released);
                let batched = unseen && revealed && !released;
                if batched {
                    unseen_paint_at.get_or_insert(now + UNSEEN_STREAM_PAINT);
                }
                queued.unwrap_or(Action::Tick(revealed && !batched))
            }
            _ = shimmer_tick.tick(), if shimmer_active => {
                let paint = !resize.pending() && !preedit_capture.in_frame();
                // The split view and the picker badge have no in-place patch.
                let full = btw_state.is_some() || state.ultracode_badge_shimmering();
                spinner_tick = paint && !full;
                Action::Tick(paint && full)
            }
            _ = activity_tick.tick() => {
                // Keep the host in step even when only the spinner is painted.
                // Always publish the main pane, regardless of BTW focus.
                sync_host_state(state, renderer);
                if !state.host_enter_pending && !preedit_capture.in_frame()
                    && !composer_paste.is_buffering()
                    && let Some(action) = take_phone_action(server, state, renderer)
                {
                    // 이미 한꺼번에 받은 설정은 항목마다 다음 80ms 틱까지 기다리지 않는다.
                    if devezcode::has_queued_setting() {
                        activity_tick.reset_immediately();
                    }
                    action_focus = SplitFocus::Main;
                    action
                } else {
                    let main_tick = state.render_tick();
                    let btw_tick = btw_state.as_mut().map(AppState::render_tick);
                    let mut redraw = notification_redraw
                        || main_tick.redraw
                        || btw_tick.as_ref().is_some_and(|tick| tick.redraw);
                    animation_tick = !notification_redraw && btw_state.is_none() && main_tick.animation_only;
                    spinner_tick = !redraw && btw_state.is_none() && main_tick.spinner_only;
                    if unseen_paint_at.is_some_and(|at| !unseen || Instant::now() >= at) {
                        unseen_paint_at = None;
                        redraw = true;
                        animation_tick = false;
                    }
                    if renderer.poll_terminal() {
                        redraw = true;
                        animation_tick = false;
                    }
                    // Ctrl+wheel font zoom changes the cell grid without always
                    // sending a `Resize`, so the size is polled here as well.
                    resize.observe(renderer.terminal_size());
                    if resize.settled() {
                        input_hub::query_graphics().await;
                        renderer.relayout()?;
                        redraw = true;
                        animation_tick = false;
                    } else if resize.pending() {
                        // Nothing painted onto a grid that is still moving survives.
                        redraw = false;
                        spinner_tick = false;
                    }
                    Action::Tick(redraw)
                }
            }
        };

        // Windows exposes a paste as many key events. Do not render between
        // those events while the composer is collecting them; rendering is
        // much slower than parsing and used to make long pastes crawl.
        let force_paint = composer_paste.take_force_paint();
        let redraw = selection_edited
            || force_paint
            || (!matches!(&action, Action::Tick(false)) && !composer_paste.is_buffering());
        let returning_from_side = matches!(&action, Action::ReturnFromSide);
        let split_handoff = (btw_state.is_some()
            && action_focus == SplitFocus::Main
            && matches!(&action, Action::Submit(_)))
        .then(|| turn_handoff(server, state, renderer));
        let mut select_all_pending = false;
        // The setting is saved once for both split panes, so both follow it.
        if let Action::PersistPromptSuggestions(enabled) = &action {
            state.set_prompt_suggestions(*enabled);
            if let Some(btw) = btw_state.as_mut() {
                btw.set_prompt_suggestions(*enabled);
            }
        }
        // Before the action runs, so a queued prompt does not carry the blocked turn.
        revert_blocked_turn(server, state).await;
        if let Some(btw) = btw_state.as_mut() {
            revert_blocked_turn(server, btw).await;
        }
        let should_quit = match action {
            // Claimed ahead of the split routing: the highlight belongs to the
            // renderer, which paints whichever composer the key came from. It is
            // taken after the paint, when the prompt rows the highlight indexes
            // are the ones on screen.
            Action::SelectComposerAll => {
                select_all_pending = true;
                false
            }
            Action::StartSide(prompt) if btw_state.is_none() => {
                if let Some(btw) = open_btw(server, state, prompt).await {
                    btw_parent_plan_expanded = collapse_main_plan_for_btw(state);
                    btw_state = Some(btw);
                    split_focus = SplitFocus::Btw;
                }
                false
            }
            Action::StartSide(_) => {
                split_focus = SplitFocus::Btw;
                false
            }
            Action::ReturnFromSide if btw_state.is_some() => {
                close_btw(server, &mut btw_state, renderer).await;
                restore_main_plan_after_btw(state, &mut btw_parent_plan_expanded);
                split_focus = SplitFocus::Main;
                false
            }
            action if btw_state.is_some() => {
                let target = focused_state_mut(state, &mut btw_state, action_focus);
                execute_split_conversation_action(
                    server,
                    target,
                    renderer,
                    &management_tx,
                    action,
                    split_handoff,
                )
                .await?
            }
            action => execute_action(server, state, renderer, &management_tx, action).await?,
        };
        state.settle_background_tasks();
        state.keep_stopped_card();
        if let Some(btw) = btw_state.as_mut() {
            btw.settle_background_tasks();
            btw.keep_stopped_card();
        }
        if returning_from_side {
            side_exit_key_guard = Some(Instant::now() + SIDE_EXIT_KEY_SETTLE);
        }
        if rex_composer_paint_at.is_none() && (redraw || (spinner_tick && !composer_paste.is_buffering())) {
            let animation_started = Instant::now();
            let animated = btw_state.is_none()
                && (animation_tick || (spinner_tick && !redraw))
                && renderer.render_animation(state.animation_view())?;
            if animated {
                perf::record_animation(animation_started.elapsed());
            }
            if redraw && !animated {
                draw_conversations(state, &mut btw_state, split_focus, renderer)?;
                notification_redraw = false;
            }
        }
        // Save after deferred completion reached the renderer, otherwise the
        // sidecar can miss the final answer that was still in the reveal queue.
        if handoff_to_save.as_deref() != Some(state.thread_id.as_str()) {
            handoff_to_save = None;
        } else if rex_composer_paint_at.is_none()
            && unseen_paint_at.is_none()
            && !notification_redraw
            && !state.stream_events_pending()
        {
            server.persist_provider_handoff(
                &state.thread_id,
                provider_handoff_snapshot(state, renderer),
            );
            handoff_to_save = None;
        }
        if prompt_suggestion_run
            .as_ref()
            .is_some_and(|(seq, _)| *seq != state.prompt_suggestion_seq())
            && let Some((_, run)) = prompt_suggestion_run.take()
        {
            run.abort();
        }
        if let Some(request) = state.take_prompt_suggestion_request() {
            let sender = management_tx.clone();
            let seq = request.seq;
            let run = server.suggest_codex_prompt(&request.thread_id, &request.turn_id, move |suggestion| {
                if let Some(suggestion) = suggestion {
                    let _ = sender.send(ManagementUpdate::PromptSuggestion { seq, suggestion });
                }
            });
            if let Some((_, previous)) = prompt_suggestion_run.take() {
                previous.abort();
            }
            prompt_suggestion_run = run.map(|run| (seq, run));
        }
        // The paint above is what tells the renderer where the prompt characters
        // ended up, so the highlight is taken from it and painted by one more.
        if select_all_pending {
            let selected = renderer.select_composer_all();
            input_log::record(|| {
                format!(
                    "  select all -> {selected} selection={:?}",
                    renderer.composer_selection_range()
                )
            });
            if selected {
                draw_conversations(state, &mut btw_state, split_focus, renderer)?;
            }
        }
        // Sent after the highlight settles for this pass, so the host's copy of
        // the flag matches what is on screen before the next key reaches it.
        renderer.report_composer_selection()?;
        if should_quit || connection_closed {
            break;
        }
    }
    Ok(())
}

fn take_phone_action(server: &BackendServer, state: &mut AppState, renderer: &mut Renderer) -> Option<Action> {
    // 선택지나 승인 창이 열려 있으면 명령이 버려지므로 닫힐 때까지 꺼내지 않는다.
    if state.has_pending_interaction() {
        return None;
    }
    let command = devezcode::take_command(state.selected_provider())?;
    if command == devezcode::PREPARE_TURN {
        if !state.can_prepare_mobile_turn()
            || !server.needs_thread(&state.thread_id, state.selected_model_name())
        {
            return None;
        }
        prepare_selected_thread(server, state);
        return Some(Action::Tick(true));
    }
    Some(match scroll_row_command(renderer, &command) {
        Some(redraw) => Action::Tick(redraw),
        None => state.run_phone_command(&command),
    })
}

/// DevezCode's scroll overlay hands the view back with `/scroll-row N` (row N on
/// top), `/scroll-row end` (the newest end) and asks for every row again with
/// `/scroll-row sync`. Returns whether to repaint, or `None` for other commands.
fn scroll_row_command(renderer: &mut Renderer, command: &str) -> Option<bool> {
    let target = command.strip_prefix("/scroll-row ")?;
    Some(match target.trim() {
        "end" => renderer.scroll_to_bottom(),
        "sync" => renderer.resend_rows(),
        row => row.parse().is_ok_and(|row| renderer.scroll_to_row(row)),
    })
}

const WHEEL_ROWS: isize = 3;
const SIDE_EXIT_KEY_SETTLE: Duration = Duration::from_millis(250);
/// How often held text is checked for its next reveal. Assistant text arrives at
/// roughly fifty characters a second, well under one per screen refresh, so what
/// the eye reads as stutter is the spacing between single characters rather than
/// the refresh rate. A tick well below one frame lets that spacing land where the
/// pace asks for it instead of on the nearest refresh boundary.
const STREAM_FRAME: Duration = Duration::from_millis(4);
/// The stock Codex status line repaints its shimmer at the same pace. Spinners
/// follow it so each glyph stays up for about as long as the next.
const SHIMMER_FRAME: Duration = Duration::from_millis(32);
/// How far behind its text an unseen terminal may fall, so the host still finds
/// recent rows in it without a paint per revealed cluster.
const UNSEEN_STREAM_PAINT: Duration = Duration::from_secs(1);

/// Windows resolves timers to the system tick — 15.6ms by default — so a 16ms
/// request alternates between one tick and two, and the reveal it drives jitters
/// between 16ms and 31ms. Raising the resolution for as long as the app runs is
/// what makes a sub-frame tick mean anything.
struct TimerResolution;

impl TimerResolution {
    fn raise() -> Self {
        #[cfg(windows)]
        // SAFETY: `timeBeginPeriod` takes a millisecond count and only changes
        // this process's timer resolution. It is paired with `timeEndPeriod` in
        // `Drop`, as the API requires.
        unsafe {
            windows_sys::Win32::Media::timeBeginPeriod(1);
        }
        Self
    }
}

impl Drop for TimerResolution {
    fn drop(&mut self) {
        #[cfg(windows)]
        // SAFETY: Undoes the matching `timeBeginPeriod(1)` above.
        unsafe {
            windows_sys::Win32::Media::timeEndPeriod(1);
        }
    }
}

fn is_paced_text_delta(method: &str) -> bool {
    matches!(
        method,
        "item/agentMessage/delta" | "item/reasoning/summaryTextDelta" | "item/plan/delta"
    )
}

fn is_side_exit_key(key: &KeyEvent) -> bool {
    key.code == KeyCode::Esc
        || (key.code == KeyCode::Char('c') && key.modifiers.contains(KeyModifiers::CONTROL))
}

/// Key-repeat records can remain queued while the parent thread is being
/// resumed. Keep extending the guard while they arrive so a held close key can
/// never become an interrupt or quit on the parent screen.
fn suppress_side_exit_key(guard: &mut Option<Instant>, key: &KeyEvent, now: Instant) -> bool {
    let Some(until) = *guard else {
        return false;
    };
    if now >= until {
        *guard = None;
        return false;
    }
    if !is_side_exit_key(key) {
        return false;
    }
    *guard = Some(now + SIDE_EXIT_KEY_SETTLE);
    true
}

#[derive(Debug, PartialEq, Eq)]
enum MouseRequest {
    Scroll(isize, u16, u16),
    SelectionStart(u16, u16),
    SelectionUpdate(u16, u16),
    SelectionEnd(u16, u16),
    ContextClick(u16, u16),
    CancelSelection,
    Hover(u16, u16),
    None,
}

enum MouseClick {
    Pick(Pick),
    Composer(usize),
    /// Wheel rows over a tall composer, from an optional start; positive moves up.
    ComposerScroll(Option<usize>, isize),
    /// Text dragged out of the panel's patch, which the next prompt quotes.
    DiffSelection(String),
}

/// Shift is the terminal's own escape hatch: holding it while dragging bypasses
/// mouse reporting in every terminal worth naming, so those events are left
/// alone and the user still gets native selection when they want it.
fn mouse_request(mouse: &MouseEvent) -> MouseRequest {
    if mouse.modifiers.contains(KeyModifiers::SHIFT) {
        return match mouse.kind {
            MouseEventKind::ScrollUp => MouseRequest::Scroll(WHEEL_ROWS, mouse.column, mouse.row),
            MouseEventKind::ScrollDown => {
                MouseRequest::Scroll(-WHEEL_ROWS, mouse.column, mouse.row)
            }
            MouseEventKind::Down(MouseButton::Left)
            | MouseEventKind::Drag(MouseButton::Left)
            | MouseEventKind::Up(MouseButton::Left) => MouseRequest::CancelSelection,
            _ => MouseRequest::None,
        };
    }
    match mouse.kind {
        MouseEventKind::ScrollUp => MouseRequest::Scroll(WHEEL_ROWS, mouse.column, mouse.row),
        MouseEventKind::ScrollDown => MouseRequest::Scroll(-WHEEL_ROWS, mouse.column, mouse.row),
        MouseEventKind::Down(MouseButton::Left) => {
            MouseRequest::SelectionStart(mouse.column, mouse.row)
        }
        MouseEventKind::Drag(MouseButton::Left) => {
            MouseRequest::SelectionUpdate(mouse.column, mouse.row)
        }
        MouseEventKind::Up(MouseButton::Left) => {
            MouseRequest::SelectionEnd(mouse.column, mouse.row)
        }
        MouseEventKind::Moved => MouseRequest::Hover(mouse.column, mouse.row),
        MouseEventKind::Down(MouseButton::Right) => {
            MouseRequest::ContextClick(mouse.column, mouse.row)
        }
        _ => MouseRequest::None,
    }
}

/// `on_click` says what a click means to the caller: chrome and overlay picks,
/// or a character boundary in the main composer.
fn renderer_mouse_action(
    renderer: &mut Renderer,
    mouse: &MouseEvent,
    on_click: impl FnOnce(MouseClick) -> Action,
) -> Action {
    let request = mouse_request(mouse);
    // Some embedded terminals deliver the press but swallow the matching
    // release.  Chrome controls must not depend on that release: activate a
    // known pick as soon as it is pressed, while plain text keeps the normal
    // drag-to-select path below. A fold line changes only the renderer, so it
    // takes the release path that reaches it.
    if let MouseRequest::SelectionStart(column, row) = request
        && let Some(pick) = renderer.pick_at(column, row)
        && !matches!(pick, Pick::History(_))
    {
        let cleared = renderer.clear_selection();
        return match on_click(MouseClick::Pick(pick)) {
            Action::Tick(changed) => Action::Tick(changed || cleared),
            action => action,
        };
    }

    match request {
        MouseRequest::ContextClick(column, row) => {
            context_click_action(renderer.pick_at(column, row), &mut std::io::stdout())
        }
        MouseRequest::Scroll(delta, column, row) if renderer.composer_scrolls_at(column, row) => {
            // The window only moves down once the cursor passes its bottom row.
            let from = if delta < 0 { renderer.composer_bottom_row_start() } else { None };
            let cleared = renderer.clear_selection();
            match on_click(MouseClick::ComposerScroll(from, delta)) {
                Action::Tick(changed) => Action::Tick(changed || cleared),
                action => action,
            }
        }
        MouseRequest::Scroll(delta, column, row) => {
            Action::Tick(renderer.wheel_at(column, row, delta))
        }
        MouseRequest::SelectionStart(column, row) => {
            Action::Tick(renderer.begin_selection(column, row))
        }
        MouseRequest::SelectionUpdate(column, row) => {
            Action::Tick(renderer.update_selection(column, row))
        }
        MouseRequest::SelectionEnd(released, row) => match renderer.finish_selection(released, row) {
            SelectionResult::Copy(text) => Action::Copy(text),
            // The quote is set aside first; the text still reaches the
            // clipboard the way any other selection does.
            SelectionResult::DiffCopy(text) => {
                on_click(MouseClick::DiffSelection(text.clone()));
                Action::CopyQuietly(text)
            }
            // A press and release on the same cell never was a drag; tool
            // headings and the session's own chrome still want that click.
            SelectionResult::Click(column, row) => {
                if let Some(text) = renderer.double_click_word(column, row) {
                    return Action::Copy(text);
                }
                // The down event painted a one-cell selection, so whatever the
                // click turns out to mean, the row has to be repainted.
                // 선택 좌표는 줄 끝 글자로 당겨지므로, 클릭 대상은 실제로 누른 칸에서 찾는다.
                match renderer.pick_at(released, row) {
                    Some(Pick::History(group_id)) => {
                        renderer.toggle_fold(group_id);
                        Action::Tick(true)
                    }
                    Some(pick) => match on_click(MouseClick::Pick(pick)) {
                        Action::Tick(_) => Action::Tick(true),
                        action => action,
                    },
                    None => {
                        if let Some(index) = renderer.composer_cursor_position(column, row) {
                            renderer.clear_selection();
                            return match on_click(MouseClick::Composer(index)) {
                                Action::Tick(_) => Action::Tick(true),
                                action => action,
                            };
                        }
                        renderer.toggle_tool_at(row);
                        Action::Tick(true)
                    }
                }
            }
            SelectionResult::None => Action::Tick(false),
        },
        MouseRequest::CancelSelection => Action::Tick(renderer.clear_selection()),
        MouseRequest::Hover(column, row) => Action::Tick(renderer.hover_at(column, row)),
        MouseRequest::None => Action::Tick(false),
    }
}

/// Clicking a reading on the chrome applies its shortest interaction. Overlay
/// picks belong to whoever painted the overlay.
fn pick_action(state: &mut AppState, pick: Pick) -> Action {
    match pick {
        Pick::VibeMode if state.is_viewing_subagent() => {
            state.cycle_subagent_vibe_mode();
            Action::Tick(true)
        }
        Pick::VibeMode => {
            let (shell, diff) = state.cycle_vibe_mode();
            Action::PersistVibeDisplayModes {
                vibe: state.vibe_mode(),
                response: state.response_length(),
                shell,
                diff,
            }
        }
        Pick::FastMode => state.run_command("/fast"),
        Pick::AutoKnowledge => state.run_command("/auto-knowledge"),
        Pick::ShellDisplayMode => {
            state.cycle_shell_display_mode();
            Action::PersistVibeDisplayModes {
                vibe: state.vibe_mode(),
                response: state.response_length(),
                shell: state.shell_display_mode(),
                diff: state.diff_display_mode(),
            }
        }
        Pick::DiffDisplayMode => {
            state.cycle_diff_display_mode();
            Action::PersistVibeDisplayModes {
                vibe: state.vibe_mode(),
                response: state.response_length(),
                shell: state.shell_display_mode(),
                diff: state.diff_display_mode(),
            }
        }
        Pick::PlanSummary => {
            state.toggle_plan_summary();
            Action::Tick(true)
        }
        Pick::PromptSection => {
            state.toggle_side_panel_prompts();
            Action::Tick(true)
        }
        Pick::ViewSubagent(id) => state.view_subagent(id),
        Pick::BackgroundTasks => state.open_background_tasks(),
        Pick::WorkflowDetail(id) => state.open_workflow_detail(&id),
        Pick::SubagentSection => {
            state.toggle_side_panel_subagents();
            Action::Tick(true)
        }
        Pick::McpSection(provider) => {
            state.toggle_side_panel_mcp(&provider);
            Action::Tick(true)
        }
        Pick::PluginSection(provider) => {
            state.toggle_side_panel_plugins(&provider);
            Action::Tick(true)
        }
        Pick::SidePanelToggle => {
            state.toggle_side_panel();
            Action::Tick(true)
        }
        Pick::SidePanelNarrower => state.adjust_side_panel_width(-1, terminal_size().0),
        Pick::SidePanelWider => state.adjust_side_panel_width(1, terminal_size().0),
        Pick::DiffSection => {
            state.toggle_side_panel_diff();
            Action::Tick(true)
        }
        Pick::DiffFile(path) => {
            state.select_side_panel_diff(path);
            Action::Tick(true)
        }
        Pick::DiffReferenceClear => Action::Tick(state.clear_diff_reference()),
        Pick::RemoveQueuedPrompt(index) => {
            state.remove_queued_prompt(index);
            Action::Tick(true)
        }
        Pick::OpenLink(target) => Action::OpenUrl(target),
        Pick::DismissArtifacts => {
            let _ = crate::state::write_dismissed_artifacts(state.dismiss_artifacts());
            Action::Tick(true)
        }
        Pick::AgentMode => state.click_agent_mode(),
        Pick::Model => state.run_command("/model"),
        Pick::EffortSetting => state.run_command("/effort"),
        Pick::ScrollToBottom => Action::ScrollToBottom,
        Pick::History(_) => Action::None,
        Pick::Prompt(block_id) => Action::ScrollToPrompt(block_id),
        Pick::RunUpdate => state.start_self_update(),
        Pick::Close => state.close_overlay(),
        Pick::Row(index) => state.click_overlay_row(index),
        Pick::Suggestion(index) => state.click_suggestion(index),
        Pick::CompletionSource(index) => state.click_completion_source(index),
        Pick::Effort(step) => state.click_effort_step(step),
        Pick::Ultracode => state.click_ultracode(),
    }
}

/// Maps a key to a transcript scroll, or `None` to let the session have it.
/// Page keys move one viewport at a time while Ctrl+Down keeps the explicit
/// shortcut to the latest row.
fn scroll_request(renderer: &Renderer, key: &KeyEvent) -> Option<isize> {
    if renderer.mode() != RenderMode::Fullscreen && !renderer.panel_scrolls() {
        return None;
    }
    if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Down {
        return Some(isize::MIN);
    }
    match key.code {
        KeyCode::PageUp => Some(renderer.page_rows()),
        KeyCode::PageDown => Some(-renderer.page_rows()),
        _ => None,
    }
}

/// `Alt+↑`는 이전 질문(`true`), `Alt+↓`는 다음 질문(`false`)을 본문 맨 위로 부른다.
fn prompt_jump_request(renderer: &Renderer, key: &KeyEvent) -> Option<bool> {
    if renderer.mode() != RenderMode::Fullscreen || key.modifiers != KeyModifiers::ALT {
        return None;
    }
    match key.code {
        KeyCode::Up => Some(true),
        KeyCode::Down => Some(false),
        _ => None,
    }
}

/// Terminal geometry changes arrive in bursts: dragging a window edge, or
/// holding Ctrl+wheel to zoom the font, fires one event per step. Every one of
/// those steps leaves the terminal reflowing rows we wrapped ourselves, so
/// painting into them mid-drag only stacks debris. This holds the repaint until
/// the grid stops moving, then asks for exactly one exact layout.
struct ResizeTracker {
    size: (u16, u16),
    settle_at: Option<Instant>,
}

impl ResizeTracker {
    /// How still the grid has to be before it counts as the user having stopped.
    /// Short enough that a single resize still feels immediate.
    const SETTLE: Duration = Duration::from_millis(80);

    fn new(size: (u16, u16)) -> Self {
        Self {
            size,
            settle_at: None,
        }
    }

    /// Records the geometry the terminal is at now, arming a relayout when it
    /// differs from the last one seen.
    fn observe(&mut self, size: (u16, u16)) {
        if size == self.size {
            return;
        }
        self.size = size;
        self.settle_at = Some(Instant::now() + Self::SETTLE);
    }

    /// A resize the terminal announced on its own. DevezCode repaints a
    /// reattached screen by bouncing the grid and letting it land back on the
    /// size it started from, so the announcement can carry no net change while
    /// rows were still dropped on screen. Arm the relayout either way: the
    /// diff paint only rewrites rows whose content moved, which leaves a
    /// steady row — the status line — blank until something else does.
    fn observe_announced(&mut self, size: (u16, u16)) {
        self.size = size;
        self.settle_at = Some(Instant::now() + Self::SETTLE);
    }

    /// True while a relayout is owed but the grid is still moving.
    fn pending(&self) -> bool {
        self.settle_at.is_some()
    }

    /// Fires once the grid has held still, so a drag is laid out at the size it
    /// ended on rather than at every step along the way.
    fn settled(&mut self) -> bool {
        let Some(deadline) = self.settle_at else {
            return false;
        };
        if Instant::now() < deadline {
            return false;
        }
        self.settle_at = None;
        true
    }
}

fn terminal_size() -> (u16, u16) {
    crossterm::terminal::size().unwrap_or((100, 30))
}

/// Waits for the background update check; parks forever once the channel is done.
async fn recv_update(receiver: &mut Option<mpsc::Receiver<String>>) -> Option<String> {
    let Some(channel) = receiver.as_mut() else {
        return std::future::pending().await;
    };
    let latest = channel.recv().await;
    if latest.is_none() {
        *receiver = None;
    }
    latest
}

async fn interrupt_turn(server: &mut BackendServer, state: &mut AppState) {
    let Some(turn_id) = state.turn_id.clone() else {
        return;
    };
    let params = json!({ "threadId": state.thread_id, "turnId": turn_id });
    if let Err(error) = server.request("turn/interrupt", params).await {
        state.set_interrupt_failed(error.to_string());
    }
}

fn local_shell_command(command: &str, cwd: &str) -> TokioCommand {
    #[cfg(windows)]
    let mut process = {
        let mut process = TokioCommand::new("powershell.exe");
        let command = format!(
            "$OutputEncoding = [Console]::OutputEncoding = [Text.UTF8Encoding]::new($false); {command}"
        );
        process
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
            .arg(command);
        process
    };
    #[cfg(not(windows))]
    let mut process = {
        let mut process = TokioCommand::new("sh");
        process.args(["-lc", command]);
        process
    };
    process.current_dir(cwd);
    child_process::isolate_backend(&mut process);
    process
}

fn local_shell_output(stdout: &[u8], stderr: &[u8]) -> String {
    let mut text = output_text::command_output(stdout).into_owned();
    if !stderr.is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str(&output_text::command_output(stderr));
    }
    let text = text.trim_end_matches(['\r', '\n']);
    if text.is_empty() {
        "No output".to_owned()
    } else {
        text.to_owned()
    }
}

async fn run_local_shell(
    state: &mut AppState,
    renderer: &mut Renderer,
    command: String,
) -> Result<Action> {
    renderer.scroll_to_bottom();
    let cwd = state.view().cwd;
    let anchor: Block = state.begin_local_shell(&command);
    draw(state, renderer)?;
    let started = Instant::now();
    let mut process = local_shell_command(&command, &cwd);
    process
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    // 셸이 다시 띄운 프로세스는 작업 개체가 잡는다. 명령이 끝나거나 dvz가 끝나면
    // 개체가 버려지면서 함께 정리된다.
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let mut stop = Some(stop);
    let run = async {
        match process.spawn() {
            Ok(child) => run_shell_child(child, stopped).await,
            Err(error) => Err(error),
        }
    };
    // 끝나지 않는 명령이 화면과 입력을 막지 않도록 틱과 입력을 계속 처리한다.
    // Esc·Ctrl+C는 응답 진행 여부와 상관없이 셸만 멈추고, 다른 키는 셸이 끝난 뒤로 미룬다.
    let result = await_deferring_input(run, SHIMMER_FRAME, |wake| match wake {
        Wake::Tick => activity_frame(state, renderer).map(|()| None),
        // 놓기 이벤트까지 여기서 삼킨다. 미뤄 두면 셸이 끝난 뒤 Ctrl+C 종료 안내가 켜진다.
        Wake::Input(Ok(Event::Key(key))) if is_side_exit_key(&key) => {
            if key.kind != KeyEventKind::Release
                && let Some(stop) = stop.take()
            {
                let _ = stop.send(());
            }
            Ok(None)
        }
        Wake::Input(event) => Ok(Some(event)),
    })
    .await?;
    let (output, exit_code, streams) = match result {
        Ok((stdout, stderr, code)) => (local_shell_output(&stdout, &stderr), code, Some((stdout, stderr))),
        Err(error) => (error.to_string(), Some(-1), None),
    };
    let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let id = state.finish_local_shell(&anchor, &command, output, exit_code, duration_ms);
    renderer.toggle_tool(id);
    // Esc로 멈춘 명령은 순정처럼 답을 청하지 않는다.
    Ok(match (exit_code, streams) {
        (Some(code), Some((stdout, stderr))) => state.submit_shell_result(
            &command,
            code,
            &output_text::command_output(&stdout),
            &output_text::command_output(&stderr),
        ),
        _ => Action::None,
    })
}

/// 셸 자식을 끝까지 기다리며 출력을 읽는다. `stopped`가 오면 작업 개체를 버려
/// 손자 프로세스까지 끝내고, 그때까지의 출력과 `None`(중단)을 돌려준다.
async fn run_shell_child(
    mut child: tokio::process::Child,
    stopped: tokio::sync::oneshot::Receiver<()>,
) -> std::io::Result<(Vec<u8>, Vec<u8>, Option<i32>)> {
    use tokio::io::AsyncReadExt;
    fn drain(pipe: Option<impl tokio::io::AsyncRead + Unpin + Send + 'static>) -> tokio::task::JoinHandle<Vec<u8>> {
        tokio::spawn(async move {
            let mut buffer = Vec::new();
            if let Some(mut pipe) = pipe {
                let _ = pipe.read_to_end(&mut buffer).await;
            }
            buffer
        })
    }
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let job = child_process::adopt_backend(&child);
    let code = tokio::select! {
        status = child.wait() => Some(status?.code().unwrap_or(-1)),
        _ = stopped => {
            let _ = child.kill().await;
            None
        }
    };
    // 작업 개체를 버려 손자 프로세스를 끝내야 파이프가 닫혀 출력이 모두 읽힌다.
    drop(job);
    // 파이프를 쥔 프로세스가 남아 있어도 중단 뒤에는 오래 기다리지 않는다.
    let grace = Duration::from_secs(2);
    let stdout = tokio::time::timeout(grace, stdout).await.map_or_else(|_| Vec::new(), Result::unwrap_or_default);
    let stderr = tokio::time::timeout(grace, stderr).await.map_or_else(|_| Vec::new(), Result::unwrap_or_default);
    Ok((stdout, stderr, code))
}

/// `dvz update`를 자식 프로세스로 돌린다. 업데이트는 수십 초가 걸리므로 메인
/// 루프를 막지 않고, 끝나면 그 출력을 전사에 남긴다.
fn start_self_update(sender: mpsc::UnboundedSender<ManagementUpdate>) {
    let Ok(exe) = std::env::current_exe() else {
        let _ = sender.send(ManagementUpdate::SelfUpdate {
            result: Err(tr("실행 파일 경로를 찾지 못했습니다.", "Couldn't find the executable path.").to_owned()),
        });
        return;
    };
    tokio::spawn(async move {
        let output = tokio::process::Command::new(exe)
            .arg("update")
            .stdin(std::process::Stdio::null())
            .output()
            .await;
        let result = match output {
            Ok(output) => {
                let text = local_shell_output(&output.stdout, &output.stderr);
                if output.status.success() {
                    Ok(text)
                } else {
                    Err(text)
                }
            }
            Err(error) => Err(error.to_string()),
        };
        let _ = sender.send(ManagementUpdate::SelfUpdate { result });
    });
}

fn thread_fork_params(state: &AppState, cwd: Option<&Path>, ephemeral: bool) -> Value {
    let mut params = json!({
        "threadId": state.thread_id,
        "model": state.selected_model_name(),
        "effort": state.selected_effort(),
        "config": { "model_reasoning_effort": state.selected_effort() },
        "claudeDeveloperInstructions": CLAUDE_DEVEZ_INSTRUCTIONS,
        "serviceTier": state.service_tier(),
        "ephemeral": ephemeral,
        "excludeTurns": true,
        "threadSource": "devez-vibe"
    });
    if let Some(cwd) = cwd {
        params["cwd"] = json!(cwd);
    }
    params
}

fn worktree_fork_params(state: &AppState, path: &Path) -> Value {
    thread_fork_params(state, Some(path), false)
}

/// Commands that wait on a backend, a CLI, or the network name the wait above
/// the composer, and their requests repaint while they run instead of freezing
/// the screen.
async fn execute_action(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    management_tx: &mpsc::UnboundedSender<ManagementUpdate>,
    action: Action,
) -> Result<bool> {
    let label = match &action {
        Action::ReloadPlugins => "Reloading",
        Action::InstallPlugin(_) => "Installing",
        Action::UninstallPlugin(_) => "Uninstalling",
        Action::AddMarketplace(_) => "Adding",
        Action::RemoveMarketplace(_) => "Removing",
        Action::SetPlugin { .. } | Action::SetSkill { .. } => "Updating",
        Action::SubmitProviderAuth(_) | Action::CompleteProviderOAuth { .. } => "Connecting",
        Action::StopTask(_) => "Stopping",
        Action::PreparePluginInstall(_)
        | Action::PreparePluginUninstall(_)
        | Action::ShowSkills
        | Action::OpenSkills { .. }
        | Action::ShowStatus
        | Action::ShowUsage
        | Action::NewThread => "Loading",
        _ => return run_action(server, state, renderer, management_tx, action).await,
    };
    state.set_host_activity(Some(label.to_owned()));
    let result = match draw(state, renderer) {
        Ok(()) => run_action(server, state, renderer, management_tx, action).await,
        Err(error) => Err(error),
    };
    state.set_host_activity(None);
    result
}

async fn run_action(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    management_tx: &mpsc::UnboundedSender<ManagementUpdate>,
    action: Action,
) -> Result<bool> {
    match action {
        action @ (Action::None
        | Action::Tick(_)
        | Action::Copy(_)
        | Action::CopyQuietly(_)
        | Action::Cut(_)
        | Action::OpenUrl(_)
        | Action::OpenLinkDirectory(_)
        | Action::SetTheme(_)
        | Action::ScrollToBottom
        | Action::ScrollToPrompt(_)
        | Action::SelectComposerAll
        | Action::Quit) => return execute_local_action(state, renderer, action),
        Action::ShowStatus => {
            let account = await_integration_panel(state, renderer, read_account(server, state)).await?;
            apply_account(state, account);
            state.show_status();
        }
        Action::ShowUsage => {
            let account = await_integration_panel(state, renderer, read_account(server, state)).await?;
            apply_account(state, account);
            state.show_usage();
        }
        Action::Submit(text) => {
            renderer.scroll_to_bottom();
            let handoff = turn_handoff(server, state, renderer);
            // The prompt and its waiting state reach the screen before the request
            // is awaited. A turn that has to build a runtime session first — the
            // first prompt after a provider switch — would otherwise hold the frame
            // for the whole round trip and read as a stall in the composer.
            draw(state, renderer)?;
            start_turn(server, state, renderer, text, Some(handoff)).await?
        }
        Action::Steer(text) => {
            renderer.scroll_to_bottom();
            let Some(turn_id) = state.turn_id.clone() else {
                // The prompt before this one is still opening its turn; this one
                // steers it once that turn has an id.
                state.defer_steer(text);
                return Ok(false);
            };
            let Some(input) = state.checked_turn_input(text.clone(), true) else { return Ok(false) };
            if !steer_turn(server, state, turn_id, &text, input).await {
                state.restore_unsent_steer();
            }
        }
        Action::RunShell(command) => {
            let action = run_local_shell(state, renderer, command).await?;
            return Box::pin(execute_action(server, state, renderer, management_tx, action)).await;
        }
        Action::RunUpdate => start_self_update(management_tx.clone()),
        Action::Interrupt => {
            interrupt_turn(server, state).await;
        }
        // Claude's bridge understands cancellation. Codex's typed answer does
        // not: interrupt its turn without ever releasing an empty answer.
        Action::CancelUserInput { id, interrupt } => {
            if claude::is_claude_request_id(&id)
                && let Err(error) = server.respond(id, json!({ "answers": {}, "cancelled": true })) {
                state.push_notice(BlockKind::Error, "Reply send failed", error.to_string());
            }
            if interrupt {
                interrupt_turn(server, state).await;
            }
        }
        Action::NewThread => return start_new_thread(server, state, renderer).await,
        Action::Worktree(name) => {
            if let Err(error) =
                await_integration_panel(state, renderer, server.release_thread(&state.thread_id)).await?
            {
                state.push_notice(BlockKind::Warning, "Session release failed", error.to_string());
                return Ok(false);
            }
            let cwd = PathBuf::from(&state.cwd);
            let result = await_with_activity(state, renderer, async move {
                tokio::task::spawn_blocking(move || worktree::prepare(&cwd, name.as_deref())).await?
            })
            .await?;
            match result {
                Ok(path) => {
                    let previous_cwd = state.cwd.clone();
                    let previous_thread = state.thread_id.clone();
                    let fork = (!state.thread_pending()).then(|| worktree_fork_params(state, &path));
                    let model = state.selected_model_name().to_owned();
                    let effort = state.selected_effort().to_owned();
                    state.attach_thread(
                        String::new(),
                        path.to_string_lossy().into_owned(),
                        &model,
                        Some(&effort),
                    );
                    state.begin_thread_switch();
                    state.set_host_loading(true);
                    state.push_notice(
                        BlockKind::System,
                        "Preparing worktree",
                        tr(
                            "파일과 대화를 준비하고 있습니다. 입력한 요청은 준비가 끝나면 실행합니다.",
                            "Preparing the files and conversation. Requests you type run once it's ready.",
                        ),
                    );
                    draw(state, renderer)?;
                    let destination = path.clone();
                    let result = await_thread(
                        ThreadWait::Start(server),
                        state,
                        renderer,
                        async {
                            tokio::task::spawn_blocking(move || worktree::checkout(&destination)).await??;
                            match fork {
                                Some(params) => {
                                    let response = server.request("thread/fork", params).await?;
                                    if response.pointer("/thread/id").and_then(Value::as_str)
                                        .filter(|id| !id.is_empty()).is_none()
                                    {
                                        anyhow::bail!(tr(
                                            "대화 복제 응답에 세션 ID가 없습니다.",
                                            "The conversation fork response has no session ID.",
                                        ));
                                    }
                                    Ok(response)
                                }
                                None => Ok(Value::Null),
                            }
                        },
                        None,
                    )
                    .await;
                    state.set_host_loading(false);
                    match result {
                        Ok(Startup::Quit) => return Ok(true),
                        Ok(Startup::Ready { thread_response, queued }) => {
                            if let Some(id) = thread_response.pointer("/thread/id").and_then(Value::as_str) {
                                let model = thread_response.get("model").and_then(Value::as_str).unwrap_or(&model);
                                let effort = thread_response.get("reasoningEffort").and_then(Value::as_str).unwrap_or(&effort);
                                state.attach_thread(id.to_owned(), path.to_string_lossy().into_owned(), &model, Some(&effort));
                                state.note_resume_id(&server.resume_id(id));
                                state.begin_cost_restore();
                                apply_claude_account_metadata(state, &thread_response);
                            }
                            state.push_notice(BlockKind::System, "Worktree ready", path.to_string_lossy());
                            if !state.has_deferred_resume()
                                && let Some(text) = queued
                            {
                                start_turn(server, state, renderer, text, None).await?;
                            }
                            if !state.thread_pending() {
                                apply_deferred_startup_actions(server, state).await;
                            }
                        }
                        Err(error) => {
                            // Keep partial files for inspection, but never run a queued prompt there.
                            state.attach_thread(previous_thread, previous_cwd, &model, Some(&effort));
                            let path = path.display();
                            state.set_request_failed(tr(
                                format!("작업 트리 전환 실패: {error}\n원래 대화와 폴더로 돌아왔습니다. 생성된 작업 트리는 보존했습니다: {path}"),
                                format!("Worktree switch failed: {error}\nBack in the original conversation and folder. The created worktree was kept: {path}"),
                            ));
                        }
                    }
                    return Ok(false);
                }
                Err(error) => {
                    state.push_notice(BlockKind::Error, "Worktree creation failed", error.to_string());
                }
            }
        }
        Action::ContinueStoppedChat(text) => {
            renderer.scroll_to_bottom();
            continue_stopped_chat(server, state, &text).await;
        }
        Action::OpenResume => open_resume_picker(server, state),
        Action::ResumeThread(target) => {
            return resume_thread(server, state, renderer, &target).await;
        }
        Action::ActivateClaude(query) => {
            begin_provider_change(state, renderer, "Claude")?;
            let catalog = await_provider(state, renderer, server.activate_claude_catalog()).await?;
            state.set_provider_changing(None);
            let next = state.activate_claude_models(parse_models(&catalog), query.as_deref());
            return Box::pin(run_action(server, state, renderer, management_tx, next)).await;
        }
        Action::ActivateCodex => activate_codex(server, state, renderer).await?,
        Action::ActivateOpenCode => {
            // 2.x keeps credentials out of `auth.json`, so a miss there asks OpenCode.
            if open_code::has_connected_provider()
                || await_provider(state, renderer, server.open_code_connected()).await?
            {
                activate_open_code(server, state, renderer).await?;
            } else {
                open_provider_connection(server, state, renderer).await?;
            }
        }
        Action::ActivateAntigravity => activate_antigravity(server, state, renderer).await?,
        Action::PersistProviderConnection {
            key_path,
            connected,
            activate_codex,
        } => {
            // The pick is already made, so the wait is named before the write:
            // the row that opened this action must not linger on screen.
            if activate_codex {
                begin_provider_change(state, renderer, "Codex")?;
            }
            match server
                .request(
                    "config/value/write",
                    config_value_write_params(key_path, &connected.to_string()),
                )
                .await
            {
                Ok(_) => {
                    if activate_codex {
                        crate::activate_codex(server, state, renderer).await?;
                    }
                }
                Err(error) => {
                    // The switch never reached disk, so the row goes back to what
                    // the next launch will actually read.
                    state.set_provider_changing(None);
                    state.restore_provider_connection(key_path, !connected);
                    state.clear_pending_provider_model();
                    state.push_notice(
                        BlockKind::Warning,
                        "Failed to save provider connection",
                        error.to_string(),
                    );
                }
            }
        }
        Action::PersistProviderModelDefault { key, value } => {
            if let Err(error) = state::write_vibe_config_value(key, &value) {
                state.push_notice(BlockKind::Warning, "Failed to save default", error.to_string());
            }
        }
        Action::PersistAutoKnowledge(enabled) => {
            if let Err(error) = state::write_project_auto_knowledge(&state.cwd, enabled) {
                state.push_notice(BlockKind::Warning, "Auto knowledge setting save failed", error.to_string());
            }
        }
        Action::PersistModelFavorites(ids) => {
            if let Err(error) = state::write_model_favorites(&ids) {
                state.push_notice(BlockKind::Warning, "Failed to save favorites", error.to_string());
            }
        }
        Action::PersistPromptSuggestions(enabled) => {
            if let Err(error) = state::write_vibe_config_value(
                state::PROMPT_SUGGESTIONS_KEY,
                if enabled { "true" } else { "false" },
            ) {
                state.push_notice(BlockKind::Warning, "Prompt suggestion setting save failed", error.to_string());
            }
        }
        Action::PersistClaudeApi { key, serving } => {
            claude::set_served_api_key((serving && !key.is_empty()).then(|| key.clone()));
            if let Err(error) = state::write_vibe_config_value(state::CLAUDE_API_KEY_KEY, &key).and_then(|()| {
                state::write_vibe_config_value(state::CLAUDE_API_SERVING_KEY, if serving { "true" } else { "false" })
            }) {
                state.push_notice(BlockKind::Warning, "API setting save failed", error.to_string());
            }
        }
        Action::PersistLanguage(english) => {
            if let Err(error) =
                state::write_vibe_config_value(language::CONFIG_KEY, language::config_value(english))
            {
                state.push_notice(BlockKind::Warning, "Language setting save failed", error.to_string());
            }
        }
        Action::PersistSkin(value) => {
            if let Err(error) = state::write_vibe_config_value(theme::SKIN_KEY, &value) {
                state.push_notice(BlockKind::Warning, "Skin setting save failed", error.to_string());
            }
        }
        Action::SetFast(enabled) => {
            // Unlike a prompt, a Fast choice can be the first thread-bound action
            // after launch or `/new`. Create the selected provider's session first
            // so `thread/settings/update` never receives an empty thread id.
            if state.thread_pending() {
                state.set_host_loading(true);
                draw(state, renderer)?;
                let opened = open_pending_thread(server, state, renderer).await;
                state.set_host_loading(false);
                if !opened? {
                    return Ok(false);
                }
            }
            set_fast_mode(server, state, enabled).await;
        }
        Action::UpdateTurnSettings { model, effort } => {
            update_turn_settings(server, state, &model, &effort).await;
        }
        Action::OpenClaudePermissions(notice) => match server
            .request("claude/permissions/status", json!({ "cwd": state.cwd }))
            .await
        {
            Ok(status) => state.open_claude_permissions(&status, notice),
            Err(error) => {
                state.push_notice(BlockKind::Error, "Claude permissions lookup failed", error.to_string())
            }
        },
        Action::UpdateClaudePermission {
            action,
            behavior,
            value,
            destination,
        } => match server
            .request(
                "claude/permissions/update",
                json!({
                    "cwd": state.cwd,
                    "action": action,
                    "behavior": behavior,
                    "value": value,
                    "destination": destination,
                }),
            )
            .await
        {
            Ok(status) => state.open_claude_permissions(
                &status,
                Some(
                    if action == "add" {
                        tr("Claude 권한 규칙을 추가했습니다.", "Added the Claude permission rule.")
                    } else {
                        tr("Claude 권한 규칙을 제거했습니다.", "Removed the Claude permission rule.")
                    }
                    .to_owned(),
                ),
            ),
            Err(error) => state.push_notice(
                BlockKind::Error,
                "Failed to change Claude permission rule",
                error.to_string(),
            ),
        },
        Action::RetryClaudePermissionDenial { tool, input } => {
            renderer.scroll_to_bottom();
            if let Err(error) = server
                .request(
                    "claude/permissions/retry",
                    json!({
                        "threadId": state.thread_id,
                        "tool": tool,
                        "input": input,
                    }),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Error,
                    "Failed to retry Claude permission",
                    error.to_string(),
                );
            }
        }
        Action::PersistShellDisplayMode(mode) => {
            if let Err(error) = server
                .request(
                    "config/value/write",
                    config_value_write_params("shell_display_mode", mode.config_value()),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Warning,
                    "Failed to save Shell display setting",
                    error.to_string(),
                );
            }
            state.persist_session_modes();
        }
        Action::PersistDiffDisplayMode(mode) => {
            if let Err(error) = server
                .request(
                    "config/value/write",
                    config_value_write_params("diff_display_mode", mode.config_value()),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Warning,
                    "Failed to save Diff display setting",
                    error.to_string(),
                );
            }
            state.persist_session_modes();
        }
        Action::PersistSidePanelWidth(width) => {
            if let Err(error) = server
                .request(
                    "config/value/write",
                    config_value_write_params("side_panel_width", &width.to_string()),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Warning,
                    "Failed to save side panel width",
                    error.to_string(),
                );
            }
        }
        Action::PersistResponseDisplayMode(mode) => {
            if let Err(error) = server
                .request(
                    "config/value/write",
                    config_value_write_params(state::RESPONSE_DISPLAY_KEY, mode.config_value()),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Warning,
                    "Failed to save Response display setting",
                    error.to_string(),
                );
            }
        }
        Action::PersistVibeDisplayModes {
            vibe,
            response,
            shell,
            diff,
        } => {
            persist_vibe_display_modes(server, state, vibe, response, shell, diff).await;
        }
        Action::PersistStatusLine { key_path, enabled } => {
            if let Err(error) = server
                .request(
                    "config/value/write",
                    config_value_write_params(key_path, &enabled.to_string()),
                )
                .await
            {
                state.push_notice(
                    BlockKind::Warning,
                    "Failed to save status line setting",
                    error.to_string(),
                );
            }
        }
        Action::StartSide(prompt) => {
            let response = server
                .request(
                    "thread/fork",
                    thread_fork_params(state, None, true),
                )
                .await;
            match response {
                Ok(response) => {
                    let thread_id = response
                        .get("thread")
                        .and_then(|thread| thread.get("id"))
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned);
                    let cwd = response
                        .get("cwd")
                        .and_then(Value::as_str)
                        .unwrap_or(&state.cwd)
                        .to_owned();
                    let model = response
                        .get("model")
                        .and_then(Value::as_str)
                        .unwrap_or_else(|| state.selected_model_name())
                        .to_owned();
                    // The fork inherits the parent's effort, so an answer that
                    // omits it must not drop the pane back to the model default.
                    let effort = response
                        .get("reasoningEffort")
                        .and_then(Value::as_str)
                        .filter(|effort| !effort.is_empty())
                        .unwrap_or_else(|| state.selected_effort())
                        .to_owned();
                    let effort = (!effort.is_empty()).then_some(effort);
                    if let Some(thread_id) = thread_id {
                        renderer.clear_screen()?;
                        state.enter_side_thread(thread_id, cwd, &model, effort.as_deref());
                        if let Some(prompt) = prompt {
                            state.begin_side_prompt(prompt.clone());
                            start_turn(server, state, renderer, prompt, None).await?;
                        }
                    } else {
                        state.push_notice(
                            BlockKind::Error,
                            "Side conversation failed",
                            tr(
                                "thread/fork 응답에 thread ID가 없습니다.",
                                "The thread/fork response did not include a thread ID.",
                            ),
                        );
                    }
                }
                Err(error) => state.push_notice(
                    BlockKind::Error,
                    "Side conversation failed",
                    error.to_string(),
                ),
            }
        }
        Action::ReturnFromSide => {
            let child_thread = state.thread_id.clone();
            let child_turn = state.turn_id.clone();
            let parent_thread = state.side_parent_thread_id().map(ToOwned::to_owned);
            // `thread/resume` rebuilds the view from stored history, which knows
            // nothing about a turn still in flight. Carry it across by hand.
            let parent_turn = state.take_side_parent_turn();
            if let Some(parent_thread) = parent_thread {
                // Only the ephemeral child IDs are used here; the parent turn
                // remains untouched while its screen is restored.
                if let Some(turn_id) = child_turn {
                    let _ = server
                        .request(
                            "turn/interrupt",
                            json!({ "threadId": child_thread, "turnId": turn_id }),
                        )
                        .await;
                }
                match resume_into_state(server, state, renderer, &parent_thread, true).await? {
                    Switched::Done(queued) => {
                        state.restore_turn(parent_turn);
                        if let Err(error) = server
                            .request("thread/unsubscribe", json!({ "threadId": child_thread }))
                            .await
                        {
                            state.push_notice(
                                BlockKind::Warning,
                                "Side cleanup failed",
                                error.to_string(),
                            );
                        }
                        return finish_thread_switch(server, state, renderer, queued).await;
                    }
                    Switched::Quit => return Ok(true),
                    // `resume_into_state` already posted the failure. Preserve
                    // the marker so retrying Esc/Ctrl+C stays on this safe path.
                    Switched::Failed => {
                        state.restore_side_parent(parent_thread, parent_turn);
                    }
                }
            }
        }
        Action::Compact => {
            // The runtime reports no assistant output while it compacts, so the
            // activity row owns the wait: spinner in, `Context compacted` out. The
            // clock starts before the request, since a runtime that only answers
            // once compaction finished would otherwise show no progress at all.
            state.begin_compaction();
            let result = await_integration_panel(
                state,
                renderer,
                server.request(
                    "thread/compact/start",
                    json!({ "threadId": state.thread_id }),
                ),
            )
            .await?;
            match result {
                Ok(response) => {
                    if let Some(id) = response.pointer("/turn/id").and_then(Value::as_str) {
                        state.set_turn_started(id.to_owned());
                    }
                }
                Err(error) => {
                    state.end_compaction();
                    state.push_notice(BlockKind::Error, "Compaction failed", error.to_string());
                }
            }
        }
        Action::StopTask(id) => {
            // 답 없는 CLI를 요청 상한까지 기다리면 화면이 멈춘다. 브리지가 5초에 먼저 끊고 알린다.
            let request = server.request("task/stop", json!({ "threadId": state.thread_id, "id": id }));
            match timeout(Duration::from_secs(6), request).await {
                Ok(Ok(_)) => {}
                Ok(Err(error)) => {
                    state.task_stop_failed();
                    state.push_notice(BlockKind::Error, "Stop failed", error.to_string());
                }
                Err(_) => {
                    state.task_stop_failed();
                    state.push_notice(
                        BlockKind::Error,
                        "Stop failed",
                        tr("Claude Code가 응답하지 않습니다.", "Claude Code did not respond."),
                    );
                }
            }
        }
        Action::RenameThread(name) => match server
            .request(
                "thread/name/set",
                json!({ "threadId": state.thread_id, "name": name }),
            )
            .await
        {
            Ok(_) => state.push_notice(
                BlockKind::System,
                "Session renamed",
                tr(format!("새 이름: {name}"), format!("New name: {name}")),
            ),
            Err(error) => state.push_notice(BlockKind::Error, "Rename failed", error.to_string()),
        },
        Action::OpenMcp(notice) => {
            // MCP servers load with the session, so build it as the first prompt would.
            if state.thread_pending() {
                state.set_host_loading(true);
                draw(state, renderer)?;
                let opened = open_pending_thread(server, state, renderer).await;
                state.set_host_loading(false);
                if !opened? {
                    return Ok(false);
                }
            }
            open_integration_loading(state, renderer, "MCP")?;
            match await_integration_panel(state, renderer, list_mcp_servers(server, state)).await? {
                Ok(response) => {
                    let model = state.selected_model_name().to_owned();
                    state.update_mcp_servers_for_model(&response, &model);
                    state.open_mcp_picker(McpServerInfo::list_from_value(&response), notice);
                }
                Err(error) => {
                    state.close_integration_loading();
                    let model = state.selected_model_name().to_owned();
                    state.note_mcp_query_error_for_model(error.to_string(), &model);
                    state.push_notice(BlockKind::Error, "MCP list failed", error.to_string());
                }
            }
        }
        Action::ReconnectMcp(name) => {
            let provider = SkillProvider::from_model(state.selected_model_name());
            let client = server.integration_client(provider.model_hint());
            let thread_id = integration_mcp_thread_id(server, state);
            let (Some(client), Some(thread_id)) = (client, thread_id) else {
                state.push_notice(
                    BlockKind::Error,
                    "MCP reconnect failed",
                    tr(
                        "현재 provider의 MCP 세션이 아직 시작되지 않았습니다.",
                        "The current provider's MCP session hasn't started yet.",
                    ),
                );
                return Ok(false);
            };
            let sender = management_tx.clone();
            tokio::spawn(async move {
                let reconnect = match provider {
                    SkillProvider::Claude => {
                        client
                            .request(
                                "mcp/reconnect",
                                json!({ "sessionId": thread_id.clone(), "name": name }),
                            )
                            .await
                    }
                    SkillProvider::Codex => {
                        client.request("config/mcpServer/reload", json!({})).await
                    }
                };
                let result = match reconnect {
                    Ok(_) => client
                        .request(
                            "mcpServerStatus/list",
                            json!({
                                "threadId": thread_id,
                                "detail": "toolsAndAuthOnly",
                                "limit": 100
                            }),
                        )
                        .await
                        .map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                };
                let _ = sender.send(ManagementUpdate::McpReconnect { provider, result });
            });
        }
        Action::SetMcpEnabled {
            provider,
            name,
            enabled,
        } => {
            let Some(client) = server.integration_client(provider.model_hint()) else {
                state.apply_mcp_enabled(
                    provider,
                    &name,
                    !enabled,
                    tr(
                        format!("{name} · 변경 실패: provider가 연결되지 않았습니다."),
                        format!("{name} · change failed: the provider isn't connected."),
                    ),
                );
                return Ok(false);
            };
            // A thread-only server has no transport in Codex's config.toml.
            // Writing just its enabled key there creates an invalid registration.
            if name == "devez-chrome" && let IntegrationClient::Codex(codex) = &client
                && let Some(id) = integration_mcp_thread_id(server, state)
                && let Some(started) = codex.default_chrome_at_start(&id)
            {
                let saved = state::write_vibe_config_value(chrome::DEFAULT_CODEX_KEY, &enabled.to_string());
                if let Err(error) = saved {
                    state.apply_mcp_enabled(provider, &name, started && chrome::default_codex_enabled(),
                        tr(format!("{name} · 변경 실패: {error}"), format!("{name} · change failed: {error}")));
                    return Ok(false);
                }
                let notice = if enabled && !started {
                    tr("새 세션부터 크롬을 사용할 수 있습니다.", "Chrome will be available in new sessions.").to_owned()
                } else {
                    format!("{name} · {}", if enabled { "On" } else { "Off" })
                };
                state.apply_mcp_enabled(provider, &name, enabled, notice);
                if let Ok(response) = await_integration_panel(state, renderer, list_mcp_servers(server, state)).await? {
                    state.refresh_mcp_entry(provider, &name, &response);
                }
                return Ok(false);
            }
            let thread_id = if provider == SkillProvider::Claude {
                let Some(id) = server.claude_thread_id(&state.thread_id) else {
                    state.apply_mcp_enabled(
                        provider,
                        &name,
                        !enabled,
                        tr(
                            "Claude 세션이 아직 시작되지 않았습니다.",
                            "The Claude session hasn't started yet.",
                        ),
                    );
                    return Ok(false);
                };
                id
            } else {
                String::new()
            };
            let (method, params) = mcp_toggle_request(provider, &thread_id, &name, enabled);
            let sender = management_tx.clone();
            tokio::spawn(async move {
                let mut result = client
                    .request(method, params)
                    .await
                    .map_err(|error| error.to_string());
                if provider == SkillProvider::Codex && result.is_ok() {
                    result = client
                        .request("config/mcpServer/reload", json!({}))
                        .await
                        .map_err(|error| error.to_string());
                }
                let _ = sender.send(ManagementUpdate::Mcp {
                    provider,
                    name,
                    enabled,
                    result,
                });
            });
        }
        Action::ConnectProvider => open_provider_connection(server, state, renderer).await?,
        Action::SubmitProviderAuth(request) => {
            let ProviderAuthRequest {
                provider_id,
                provider_name,
                method_index,
                kind,
                inputs,
                api_key,
            } = *request;
            match kind {
                ProviderAuthKind::Api => {
                    let Some(api_key) = api_key else {
                        state.push_notice(
                            BlockKind::Error,
                            "Provider connection failed",
                            tr(
                                "API 키가 입력되지 않았습니다.\n/connect에서 provider를 고르고 API 키를 입력하세요.",
                                "No API key was provided.\nUse /connect to select a provider and enter an API key.",
                            ),
                        );
                        return Ok(false);
                    };
                    let request = server.set_provider_api_key(&provider_id, &api_key, &inputs);
                    match await_integration_panel(state, renderer, request).await? {
                        Ok(()) => {
                            refresh_provider_models(server, state, renderer, &provider_name).await?;
                        }
                        Err(error) => state.push_notice(
                            BlockKind::Error,
                            "Provider connection failed",
                            error.to_string(),
                        ),
                    }
                }
                ProviderAuthKind::OAuth => {
                    let request = server.authorize_provider_oauth(&provider_id, method_index, &inputs);
                    match await_integration_panel(state, renderer, request).await? {
                        Ok(authorization) => {
                            let url = authorization
                                .get("url")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned();
                            let callback_method = authorization
                                .get("method")
                                .and_then(Value::as_str)
                                .unwrap_or("auto")
                                .to_owned();
                            let instructions = authorization
                                .get("instructions")
                                .and_then(Value::as_str)
                                .unwrap_or(tr("브라우저에서 인증을 완료하세요.", "Finish authenticating in the browser."))
                                .to_owned();
                            state.open_provider_oauth(
                                provider_id.clone(),
                                provider_name.clone(),
                                method_index,
                                url.clone(),
                                instructions,
                                &callback_method,
                            );
                            if !url.is_empty()
                                && let Err(error) = open_url(&url)
                            {
                                state.push_notice(
                                    BlockKind::Warning,
                                    "Browser open failed",
                                    error.to_string(),
                                );
                            }
                            draw(state, renderer)?;
                            if callback_method == "auto" {
                                let request =
                                    server.complete_provider_oauth(&provider_id, method_index, None);
                                match await_integration_panel(state, renderer, request).await? {
                                    Ok(()) => {
                                        refresh_provider_models(server, state, renderer, &provider_name)
                                            .await?;
                                    }
                                    Err(error) => {
                                        state.provider_connection_failed(error.to_string())
                                    }
                                }
                            }
                        }
                        Err(error) => state.push_notice(
                            BlockKind::Error,
                            "Failed to start OAuth",
                            error.to_string(),
                        ),
                    }
                }
            }
        }
        Action::CompleteProviderOAuth {
            provider_id,
            provider_name,
            method,
            code,
        } => {
            let request = server.complete_provider_oauth(&provider_id, method, Some(&code));
            match await_integration_panel(state, renderer, request).await? {
                Ok(()) => refresh_provider_models(server, state, renderer, &provider_name).await?,
                Err(error) => {
                    state.push_notice(BlockKind::Error, "OAuth connection failed", error.to_string())
                }
            }
        }
        Action::McpLogin(name) => {
            let model = state.selected_model_name().to_owned();
            let claude = claude::is_claude_model(&model);
            let Some(thread_id) = integration_mcp_thread_id(server, state) else {
                state.push_notice(
                    BlockKind::Error,
                    "MCP login failed",
                    tr(
                        "MCP 세션이 아직 시작되지 않았습니다.",
                        "The MCP session hasn't started yet.",
                    ),
                );
                return Ok(false);
            };
            let Some(client) = server.integration_client(&model) else {
                state.push_notice(
                    BlockKind::Error,
                    "MCP login failed",
                    tr("현재 provider가 연결되지 않았습니다.", "The current provider is not connected."),
                );
                return Ok(false);
            };
            let (method, params) = if claude {
                (
                    "mcp/login",
                    json!({ "sessionId": thread_id, "name": name.clone() }),
                )
            } else {
                (
                    "mcpServer/oauth/login",
                    json!({
                        "name": name.clone(),
                        "threadId": thread_id,
                        "timeoutSecs": 300
                    }),
                )
            };
            let sender = management_tx.clone();
            tokio::spawn(async move {
                let result = client
                    .request(method, params)
                    .await
                    .map_err(|error| error.to_string());
                let _ = sender.send(ManagementUpdate::McpLogin {
                    name,
                    claude,
                    result,
                });
            });
        }
        Action::StartLogin(method) => {
            // The modal normally blocks input, so this only guards a stale login id.
            if let Some(login_id) = state.active_login_id().map(ToOwned::to_owned) {
                let _ = server
                    .request("account/login/cancel", json!({ "loginId": login_id }))
                    .await;
            }
            match server
                .request(
                    "account/login/start",
                    json!({ "type": method.param_type() }),
                )
                .await
            {
                Ok(response) => start_login_flow(state, method, &response),
                Err(error) => state.push_notice(BlockKind::Error, "Login failed", error.to_string()),
            }
        }
        Action::CancelLogin(login_id) => {
            // Drop the modal first; the server call is best-effort cleanup.
            state.cancel_login_notice();
            if let Err(error) = server
                .request("account/login/cancel", json!({ "loginId": login_id }))
                .await
            {
                state.push_notice(BlockKind::Warning, "Sign-in cancel failed", error.to_string());
            }
        }
        Action::Logout => match server.request("account/logout", json!({})).await {
            Ok(_) => state.apply_logout(),
            Err(error) => state.push_notice(BlockKind::Error, "Sign-out failed", error.to_string()),
        },
        Action::OpenPlugins { scope, notice } => {
            open_integration_loading(state, renderer, "Plugins")?;
            match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
                Ok(response) => {
                    let catalog = PluginCatalog::from_value(&response);
                    state.update_plugins(&response);
                    state.open_plugin_picker(catalog, scope, notice);
                }
                Err(error) => {
                    state.close_integration_loading();
                    state.push_notice(BlockKind::Error, "Plugin list failed", error.to_string())
                }
            }
        }
        Action::OpenPluginDetail { target, origin } => {
            let params = if let Some(path) = target.marketplace_path.as_deref() {
                json!({
                    "pluginName": target.name,
                    "marketplacePath": path,
                    "cwds": [state.cwd]
                })
            } else {
                json!({
                    "pluginName": target.name,
                    "remoteMarketplaceName": target.remote_marketplace_name,
                    "cwds": [state.cwd]
                })
            };
            open_integration_loading(state, renderer, "Plugin")?;
            // The catalogue is refetched alongside the detail so the page shows
            // the plugin's current install state, not the state it had when the
            // list was drawn.
            let (detail, list) = await_integration_panel(state, renderer, async {
                tokio::join!(
                    integration_request(server, state, "plugin/read", params),
                    list_plugins(server, state)
                )
            })
            .await?;
            match (detail, list) {
                (Ok(detail), Ok(list)) => {
                    let catalog = PluginCatalog::from_value(&list);
                    state.open_plugin_detail(
                        catalog,
                        target,
                        PluginDetail::from_value(&detail),
                        origin,
                    );
                }
                (Err(error), _) | (_, Err(error)) => {
                    state.close_integration_loading();
                    state.push_notice(
                        BlockKind::Error,
                        "Failed to load plugin details",
                        error.to_string(),
                    )
                }
            }
        }
        Action::ConfirmPluginInstall(plugin) => state.confirm_plugin_install(&plugin),
        Action::ConfirmPluginUninstall(plugin) => state.confirm_plugin_uninstall(&plugin),
        Action::PreparePluginInstall(query) => match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
            Ok(response) => match PluginCatalog::from_value(&response).resolve(&query) {
                Some(plugin) if plugin.installed && !plugin.enabled => state.push_notice(
                    BlockKind::System,
                    "Already installed",
                    format!(
                        "{} · disabled\n/plugins enable {query}",
                        plugin.display_name
                    ),
                ),
                Some(plugin) if plugin.installed => state.push_notice(
                    BlockKind::System,
                    "Already installed",
                    plugin.display_name.clone(),
                ),
                Some(plugin) if !plugin.available => state.push_notice(
                    BlockKind::Error,
                    "Plugin can't be installed",
                    tr(
                        format!("{}은(는) 관리자 정책으로 비활성화되어 있습니다.", plugin.display_name),
                        format!("{} is disabled by an admin policy.", plugin.display_name),
                    ),
                ),
                Some(plugin) => state.confirm_plugin_install(plugin),
                None => state.push_notice(
                    BlockKind::Error,
                    "Plugin not found",
                    tr(
                        format!("{query}\n/plugins에서 정확한 이름을 확인하세요."),
                        format!("{query}\nCheck the exact name in /plugins."),
                    ),
                ),
            },
            Err(error) => {
                state.push_notice(BlockKind::Error, "Plugin lookup failed", error.to_string())
            }
        },
        Action::PreparePluginUninstall(query) => match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
            Ok(response) => match PluginCatalog::from_value(&response).resolve(&query) {
                Some(plugin) if plugin.installed && !plugin.uninstall_allowed => state.push_notice(
                    BlockKind::Warning,
                    "Plugin can't be removed",
                    tr(
                        format!("{}은(는) 관리자에 의해 설치되었습니다.", plugin.display_name),
                        format!("{} was installed by an admin.", plugin.display_name),
                    ),
                ),
                Some(plugin) if plugin.installed => state.confirm_plugin_uninstall(plugin),
                Some(plugin) => state.push_notice(
                    BlockKind::Warning,
                    "Plugin not installed",
                    plugin.display_name.clone(),
                ),
                None => state.push_notice(
                    BlockKind::Error,
                    "Plugin not found",
                    tr(
                        format!("{query}\n/plugins에서 정확한 이름을 확인하세요."),
                        format!("{query}\nCheck the exact name in /plugins."),
                    ),
                ),
            },
            Err(error) => {
                state.push_notice(BlockKind::Error, "Plugin lookup failed", error.to_string())
            }
        },
        Action::SetPlugin { query, enabled } => match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
            Ok(response) => match PluginCatalog::from_value(&response).resolve(&query) {
                Some(plugin) if !plugin.installed => state.push_notice(
                    BlockKind::Warning,
                    "Plugin not installed",
                    tr(
                        format!("{}\n먼저 /plugins install {query}", plugin.display_name),
                        format!("{}\nInstall it first with /plugins install {query}", plugin.display_name),
                    ),
                ),
                Some(plugin) if !plugin.toggle_allowed => state.push_notice(
                    BlockKind::Warning,
                    "Plugin can't be changed",
                    tr(
                        format!("{}은(는) 관리자 정책으로 관리됩니다.", plugin.display_name),
                        format!("{} is managed by an admin policy.", plugin.display_name),
                    ),
                ),
                Some(plugin) if plugin.enabled == enabled => state.push_notice(
                    BlockKind::System,
                    "Plugin unchanged",
                    if enabled {
                        tr(
                            format!("{} · 이미 활성화됨", plugin.display_name),
                            format!("{} · already enabled", plugin.display_name),
                        )
                    } else {
                        tr(
                            format!("{} · 이미 비활성화됨", plugin.display_name),
                            format!("{} · already disabled", plugin.display_name),
                        )
                    },
                ),
                Some(plugin) => {
                    let request =
                        write_plugin_enabled(server, state, &plugin.id, plugin.scope.as_deref(), enabled);
                    if let Err(error) = await_integration_panel(state, renderer, request).await? {
                        state.push_notice(
                            BlockKind::Error,
                            "Failed to update plugin",
                            error.to_string(),
                        );
                    } else {
                        state.push_notice(
                            BlockKind::System,
                            "✓ Plugin updated",
                            format!(
                                "{} · {}{}",
                                plugin.display_name,
                                if enabled { "enabled" } else { "disabled" },
                                if claude::is_claude_model(state.selected_model_name()) {
                                    tr("\n새 대화부터 적용됩니다.", "\nApplies from the next conversation.")
                                } else {
                                    ""
                                }
                            ),
                        );
                        let _ = refresh_integrations(server, state, renderer, true).await;
                    }
                }
                None => state.push_notice(
                    BlockKind::Error,
                    "Plugin not found",
                    tr(
                        format!("{query}\n/plugins에서 정확한 이름을 확인하세요."),
                        format!("{query}\nCheck the exact name in /plugins."),
                    ),
                ),
            },
            Err(error) => {
                state.push_notice(BlockKind::Error, "Plugin lookup failed", error.to_string())
            }
        },
        Action::SetPluginEnabled { plugin, enabled } => {
            let model = state.selected_model_name().to_owned();
            let provider = SkillProvider::from_model(&model);
            let (method, params) =
                plugin_write_request(&model, &plugin.id, plugin.scope.as_deref(), enabled);
            match server.integration_client(&model) {
                Some(client) => {
                    let sender = management_tx.clone();
                    let id = plugin.id;
                    let name = plugin.display_name;
                    tokio::spawn(async move {
                        let result = client
                            .request(method, params)
                            .await
                            .map_err(|error| error.to_string());
                        let _ = sender.send(ManagementUpdate::Plugin {
                            provider,
                            id,
                            name,
                            enabled,
                            result,
                        });
                    });
                }
                None => {
                    state.apply_plugin_enabled(
                        provider,
                        &plugin.id,
                        !enabled,
                        tr(
                            format!("{} · 변경 실패: provider가 연결되지 않았습니다.", plugin.display_name),
                            format!("{} · change failed: the provider isn't connected.", plugin.display_name),
                        ),
                    );
                }
            }
        }
        Action::OpenMarketplaces(notice) => {
            open_integration_loading(state, renderer, "Marketplaces")?;
            match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
                Ok(response) => {
                    state.open_marketplace_picker(&PluginCatalog::from_value(&response), notice);
                }
                Err(error) => {
                    state.close_integration_loading();
                    state.push_notice(
                        BlockKind::Error,
                        "Failed to load marketplaces",
                        error.to_string(),
                    )
                }
            }
        }
        Action::ConfirmMarketplaceAdd(source) => state.confirm_marketplace_add(source.trim()),
        Action::ConfirmMarketplaceRemove(name) => state.confirm_marketplace_remove(name.trim()),
        Action::AddMarketplace(source) => {
            // `owner/repo@ref` is the shorthand the Codex CLI accepts, and the
            // ref travels in its own field over the wire.
            let (source, ref_name) = split_marketplace_ref(&source);
            let mut params = json!({ "source": source });
            if let Some(ref_name) = ref_name {
                params["refName"] = Value::String(ref_name.to_owned());
            }
            let request = integration_request(server, state, "marketplace/add", params);
            match await_integration_panel(state, renderer, request).await? {
                Ok(response) => {
                    let already = response
                        .get("alreadyAdded")
                        .and_then(Value::as_bool)
                        .unwrap_or(false);
                    let root = response
                        .get("installedRoot")
                        .and_then(Value::as_str)
                        .unwrap_or(source);
                    let _ = refresh_integrations(server, state, renderer, true).await;
                    reopen_marketplaces(
                        server,
                        state,
                        renderer,
                        if already {
                            tr(format!("이미 추가되어 있습니다 · {root}"), format!("Already added · {root}"))
                        } else {
                            tr(format!("추가했습니다 · {root}"), format!("Added · {root}"))
                        },
                    )
                    .await?;
                }
                Err(error) => state.push_notice(
                    BlockKind::Error,
                    "Failed to add marketplace",
                    error.to_string(),
                ),
            }
        }
        Action::RemoveMarketplace(name) => {
            let request = integration_request(
                server,
                state,
                "marketplace/remove",
                json!({ "marketplaceName": name }),
            );
            match await_integration_panel(state, renderer, request).await? {
                Ok(_) => {
                    let _ = refresh_integrations(server, state, renderer, true).await;
                    let notice = tr(format!("제거했습니다 · {name}"), format!("Removed · {name}"));
                    reopen_marketplaces(server, state, renderer, notice).await?;
                }
                Err(error) => state.push_notice(
                    BlockKind::Error,
                    "Failed to remove marketplace",
                    error.to_string(),
                ),
            }
        }
        Action::ReloadPlugins => {
            // Re-reading the catalogues is what makes new skills and mentions
            // usable; restarting the MCP servers is what makes a plugin's tools
            // usable. Neither implies the other, so a reload does both.
            let integrations = refresh_integrations(server, state, renderer, true).await;
            let model = state.selected_model_name().to_owned();
            let using_claude = claude::is_claude_model(&model);
            let reconnect = if using_claude {
                let request = integration_request(server, state, "plugin/reload", json!({}));
                await_integration_panel(state, renderer, request).await?
            } else {
                let request = server.request("config/mcpServer/reload", json!({}));
                await_integration_panel(state, renderer, request).await?
            };
            let mcp_response = if reconnect.is_ok() {
                match await_integration_panel(state, renderer, list_mcp_servers(server, state)).await? {
                    Ok(response) => {
                        state.update_mcp_servers_for_model(&response, &model);
                        Some(response)
                    }
                    Err(error) => {
                        state.note_mcp_query_error_for_model(error.to_string(), &model);
                        None
                    }
                }
            } else {
                None
            };
            let servers = (!using_claude)
                .then(|| mcp_response.as_ref().map(McpServerInfo::list_from_value))
                .flatten();
            let report = format_reload_report(
                integrations.as_ref().err().map(ToString::to_string),
                reconnect.as_ref().err().map(ToString::to_string),
                servers.as_deref(),
            );
            let headline = if using_claude {
                tr(
                    "Claude 플러그인 설정을 다시 읽었습니다. 새 대화부터 적용됩니다.",
                    "Reloaded Claude plugin settings. They apply from the next conversation.",
                )
            } else {
                tr("플러그인을 다시 불러왔습니다.", "Reloaded plugins.")
            };
            if integrations.is_err() || reconnect.is_err() {
                state.push_notice(BlockKind::Warning, headline, report);
            } else {
                // An untitled note renders as a bare `◆` row, without the card.
                let body = [headline, report.as_str()].join("\n");
                state.push_notice(BlockKind::System, "", body.trim_end());
            }
        }
        Action::UpgradeMarketplaces(name) => {
            let title = if name.is_some() { "Updating marketplace" } else { "Updating marketplaces" };
            open_integration_loading(state, renderer, title)?;
            let request = integration_request(
                server,
                state,
                "marketplace/upgrade",
                json!({ "marketplaceName": name }),
            );
            let result = await_integration_panel(state, renderer, request).await?;
            // A partial failure still refreshed the others, so the lists are
            // reread either way and the panel stays open on the outcome.
            let _ = refresh_integrations(server, state, renderer, true).await;
            let notice = match result {
                Ok(response) => format_upgrade_result(&response),
                Err(error) => {
                    state.push_notice(
                        BlockKind::Error,
                        "Failed to update marketplace",
                        error.to_string(),
                    );
                    tr(
                        "갱신하지 못했습니다. 위 알림을 확인하세요.",
                        "Update failed. See the notice above.",
                    )
                    .to_owned()
                }
            };
            reopen_marketplaces(server, state, renderer, notice).await?;
        }
        Action::InstallPlugin(target) => {
            let using_claude = claude::is_claude_model(state.selected_model_name());
            let request = integration_request(
                server,
                state,
                "plugin/install",
                json!({
                    "pluginName": target.plugin_name,
                    "marketplacePath": target.marketplace_path,
                    "remoteMarketplaceName": target.remote_marketplace_name
                }),
            );
            match await_integration_panel(state, renderer, request).await? {
                Ok(response) => {
                    let auth = format_apps_needing_auth(&response);
                    // Skills and mentions come from the catalogue the refresh
                    // below re-reads, so they are live at once; a bundled MCP
                    // server only starts on a reconnect.
                    let base = if using_claude {
                        tr(
                            "설치했습니다. 새 대화부터 Skill과 도구가 적용됩니다.",
                            "Installed. Its skills and tools apply from the next conversation.",
                        )
                    } else {
                        tr(
                            "Skill과 멘션은 바로 사용할 수 있습니다.\n\
                             MCP 서버가 포함된 플러그인이면 /reload-plugins로 적용하세요.",
                            "Skills and mentions are ready to use now.\n\
                             If the plugin bundles an MCP server, apply it with /reload-plugins.",
                        )
                    };
                    state.push_notice(
                        BlockKind::System,
                        "✓ Plugin installed",
                        if auth.is_empty() {
                            base.to_owned()
                        } else {
                            tr(
                                format!("{base}\n\n연결이 필요한 서비스:\n{auth}"),
                                format!("{base}\n\nServices that need a connection:\n{auth}"),
                            )
                        },
                    );
                    let _ = refresh_integrations(server, state, renderer, true).await;
                }
                Err(error) => {
                    state.push_notice(BlockKind::Error, "Plugin install failed", error.to_string())
                }
            }
        }
        Action::UninstallPlugin(target) => {
            let using_claude = claude::is_claude_model(state.selected_model_name());
            let request = integration_request(
                server,
                state,
                "plugin/uninstall",
                json!({ "pluginId": target.plugin_id }),
            );
            match await_integration_panel(state, renderer, request).await? {
                Ok(_) => {
                    state.push_notice(
                        BlockKind::System,
                        "✓ Plugin uninstalled",
                        if using_claude {
                            tr(
                                format!("{} · 새 대화부터 제외됩니다.", target.display_name),
                                format!("{} · excluded from the next conversation.", target.display_name),
                            )
                        } else {
                            tr(
                                format!(
                                    "{} · Skill과 멘션은 즉시 사라집니다.\n\
                                     MCP 도구가 있었다면 /reload-plugins로 정리하세요.",
                                    target.display_name
                                ),
                                format!(
                                    "{} · its skills and mentions are gone now.\n\
                                     If it had MCP tools, clean them up with /reload-plugins.",
                                    target.display_name
                                ),
                            )
                        },
                    );
                    let _ = refresh_integrations(server, state, renderer, true).await;
                }
                Err(error) => {
                    state.push_notice(BlockKind::Error, "Plugin removal failed", error.to_string())
                }
            }
        }
        Action::ShowSkills => {
            if open_code::is_open_code_model(state.selected_model_name()) {
                open_integration_loading(state, renderer, "Skills")?;
                let cwd = PathBuf::from(&state.cwd);
                let result = match server.open_code_provider_api() {
                    Some(api) => await_integration_panel(state, renderer, api.skills(&cwd)).await?,
                    None => Err(anyhow::anyhow!(tr(
                        "OpenCode의 Skill 조회 연결이 없습니다.",
                        "OpenCode has no connection for looking up skills.",
                    ))),
                };
                match result {
                    Ok(response) => state.open_skills_picker(None, &response, None),
                    Err(error) => {
                        state.close_integration_loading();
                        state.push_notice(
                            BlockKind::Error,
                            "Skill lookup failed",
                            error.to_string(),
                        );
                    }
                }
            } else {
                let provider = SkillProvider::from_model(state.selected_model_name());
                open_skills(server, state, renderer, provider, None).await?;
            }
        }
        Action::OpenSkills { provider, notice } => {
            open_skills(server, state, renderer, provider, notice).await?;
        }
        Action::SetSkill {
            provider,
            name,
            enabled,
        } => {
            let cwd = state.cwd.clone();
            let skills = await_integration_panel(state, renderer, list_skills(server, &cwd, false, provider)).await?;
            let notice = match skills.map(|skills| resolve_skill(&skills, &name)) {
                Ok(Some(skill)) if skill.enabled == enabled => {
                    if enabled {
                        tr(format!("{} · 이미 켜짐", skill.name), format!("{} · already on", skill.name))
                    } else {
                        tr(format!("{} · 이미 꺼짐", skill.name), format!("{} · already off", skill.name))
                    }
                }
                Ok(Some(skill)) => {
                    let request = write_skill_enabled(
                        server,
                        &cwd,
                        provider,
                        &skill.path,
                        skill.source.as_deref(),
                        &skill.scope,
                        enabled,
                    );
                    match await_integration_panel(state, renderer, request).await? {
                        Ok(response) => {
                            let effective = response
                                .get("effectiveEnabled")
                                .and_then(Value::as_bool)
                                .unwrap_or(enabled);
                            format!("{} · {}", skill.name, if effective { "On" } else { "Off" })
                        }
                        Err(error) => tr(
                            format!("{} · 변경 실패: {error}", skill.name),
                            format!("{} · change failed: {error}", skill.name),
                        ),
                    }
                }
                Ok(None) => tr(
                    format!("{name} · Skill을 찾을 수 없습니다."),
                    format!("{name} · skill not found."),
                ),
                Err(error) => {
                    state.push_notice(BlockKind::Error, "Skill lookup failed", error.to_string());
                    return Ok(false);
                }
            };
            open_skills(server, state, renderer, provider, Some(notice)).await?;
        }
        Action::SetSkillEnabled {
            provider,
            name,
            path,
            source,
            scope,
            enabled,
        } => {
            let request = skill_write_request(
                &state.cwd,
                provider,
                &path,
                source.as_deref(),
                &scope,
                enabled,
            );
            let client = server.integration_client(provider.model_hint());
            match (request, client) {
                (Ok((method, params)), Some(client)) => {
                    let sender = management_tx.clone();
                    tokio::spawn(async move {
                        let result = client
                            .request(method, params)
                            .await
                            .map_err(|error| error.to_string());
                        let _ = sender.send(ManagementUpdate::Skill {
                            provider,
                            name,
                            path,
                            source,
                            enabled,
                            result,
                        });
                    });
                }
                (Err(error), _) => {
                    state.apply_skill_enabled(
                        provider,
                        &path,
                        source.as_deref(),
                        !enabled,
                        Some(tr(
                            format!("{name} · 변경 실패: {error}"),
                            format!("{name} · change failed: {error}"),
                        )),
                    );
                }
                (_, None) => {
                    state.apply_skill_enabled(
                        provider,
                        &path,
                        source.as_deref(),
                        !enabled,
                        Some(tr(
                            format!("{name} · 변경 실패: provider가 연결되지 않았습니다."),
                            format!("{name} · change failed: the provider isn't connected."),
                        )),
                    );
                }
            }
        }
        Action::RefreshSkills => {
            let provider = SkillProvider::from_model(state.selected_model_name());
            match list_skills(server, &state.cwd, true, provider).await {
                Ok(response) => state.update_skills_for_provider(provider, &response),
                Err(error) => {
                    state.push_notice(BlockKind::Warning, "Skill refresh failed", error.to_string())
                }
            }
        }
        // The pick is already live for this session; this only makes it stick.
        Action::PersistModelDefault {
            model,
            effort,
            provider_key,
        } => {
            if let Err(error) =
                state::write_vibe_config_value(provider_key, &format!("{model} {effort}"))
            {
                state.push_notice(BlockKind::Warning, "Failed to save default", error.to_string());
            }
            let writes = [("model", model), ("model_reasoning_effort", effort)];
            for (key, value) in writes {
                if let Err(error) = server
                    .request("config/value/write", config_value_write_params(key, &value))
                    .await
                {
                    state.push_notice(
                        BlockKind::Warning,
                        "Failed to save default",
                        format!("{key}: {error}"),
                    );
                    break;
                }
            }
        }
        Action::RpcResponse { id, result } => {
            if let Err(error) = server.respond(id, result.clone()) {
                state.restore_failed_question_response(&result);
                state.push_notice(BlockKind::Error, "Reply send failed", error.to_string());
            }
        }
        Action::RpcError { id, message } => {
            if let Err(error) = server.respond_error(id, -32601, &message) {
                state.push_notice(BlockKind::Error, "Error reply failed", error.to_string());
            }
        }
    }
    Ok(false)
}

// 전환 중 들어온 키를 한꺼번에 재생하면 Enter까지 붙여넣기의 줄바꿈으로 묶인다.
// 입력 시점에 글자와 붙여넣기를 구분하고 전송 키만 새 제공자가 정해진 뒤 처리한다.
async fn await_provider<T>(
    state: &mut AppState,
    renderer: &mut Renderer,
    request: impl Future<Output = T>,
) -> Result<T> {
    match await_thread(ThreadWait::Provider, state, renderer, async { Ok(request.await) }, None).await? {
        Startup::Ready { thread_response, .. } => Ok(thread_response),
        Startup::Quit => Err(QuitWhileConnecting.into()),
    }
}

/// Brings the Codex app-server up and moves the session onto it. Reached from
/// `/provider`, both when Codex is already connected and right after the pick
/// that connected it.
async fn activate_codex(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<()> {
    begin_provider_change(state, renderer, "Codex")?;
    match await_provider(state, renderer, server.start_codex()).await? {
        Ok(()) => match await_provider(state, renderer, server.codex_model_catalog()).await? {
            Ok(response) => {
                state.replace_codex_models(parse_models(&response));
                state.switch_to_codex();
            }
            Err(error) => {
                state.clear_pending_provider_model();
                state.push_notice(BlockKind::Error, "Codex model lookup failed", error.to_string())
            }
        },
        Err(error) => {
            state.clear_pending_provider_model();
            state.push_notice(BlockKind::Error, "Codex unavailable", error.to_string());
        }
    }
    state.set_provider_changing(None);
    Ok(())
}

/// A runtime swap waits on a backend launch. The screen leaves the picker right
/// away and names the wait, so a prompt typed before the pick never looks like
/// it is still sitting in the composer.
fn begin_provider_change(
    state: &mut AppState,
    renderer: &mut Renderer,
    provider: &'static str,
) -> Result<()> {
    state.set_provider_changing(Some(provider));
    draw(state, renderer)
}

async fn activate_open_code(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<()> {
    begin_provider_change(state, renderer, "OpenCode")?;
    match await_provider(state, renderer, server.start_open_code()).await? {
        Ok(()) => match await_provider(state, renderer, server.open_code_model_catalog(None)).await? {
            Ok(response) => {
                state.replace_open_code_models(parse_models(&response));
                state.switch_to_open_code();
                // 전환 직후 헤더가 이전 런타임의 계정·플랜을 들고 있지 않게 한다.
                refresh_account(server, state).await;
            }
            Err(error) => {
                state.clear_pending_provider_model();
                state.push_notice(
                    BlockKind::Error,
                    "Failed to load OpenCode models",
                    error.to_string(),
                );
            }
        },
        Err(error) => {
            state.clear_pending_provider_model();
            state.push_notice(BlockKind::Error, "OpenCode unavailable", error.to_string());
        }
    }
    state.set_provider_changing(None);
    Ok(())
}

/// Claude와 Codex처럼 연결을 저장해, 새 세션의 `/provider`와 폰에도 연결된 것으로 보인다.
fn remember_antigravity(state: &mut AppState, connected: bool) {
    state.set_antigravity_connected(connected);
    if let Err(error) = state::write_vibe_config_value(state::ANTIGRAVITY_PROVIDER_KEY, &connected.to_string()) {
        state.push_notice(BlockKind::Warning, "Failed to save provider connection", error.to_string());
    }
}

async fn activate_antigravity(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<()> {
    begin_provider_change(state, renderer, "Antigravity")?;
    match await_provider(state, renderer, server.start_antigravity()).await? {
        Ok(response) => {
            state.replace_antigravity_models(parse_models(&response));
            state.switch_to_antigravity();
            remember_antigravity(state, true);
            refresh_account(server, state).await;
        }
        Err(error) => {
            let error = format!("{error:#}");
            state.clear_pending_provider_model();
            // 로그아웃했거나(ACP의 인증 필요 코드) 지웠을 때만 잊는다. 잠깐의 실패로 잊으면 폰의 목록에서 사라져 다시 고를 수 없다.
            if error.contains("-32000") || !open_code::antigravity_installed() {
                remember_antigravity(state, false);
            }
            state.push_notice(BlockKind::Error, "Antigravity unavailable", error);
        }
    }
    state.set_provider_changing(None);
    Ok(())
}

async fn open_provider_connection(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<()> {
    state.open_provider_loading();
    draw(state, renderer)?;
    match await_integration_panel(state, renderer, server.provider_catalog()).await? {
        Ok(catalog) => state.open_provider_picker(&catalog),
        Err(error) => state.provider_connection_failed(error.to_string()),
    }
    Ok(())
}

/// Switches to the `/mcp` or `/plugins` panel before its data is requested, so
/// the screen answers the key at once.
fn open_integration_loading(
    state: &mut AppState,
    renderer: &mut Renderer,
    title: &'static str,
) -> Result<()> {
    state.open_integration_loading(title);
    draw(state, renderer)
}

/// Keeps a loading panel's or the activity row's dots moving until `request`
/// answers. Nothing else changes meanwhile, so it repaints from the same shared
/// borrow the request holds; keys stay queued for whatever the answer opens.
async fn await_integration_panel<T>(
    state: &AppState,
    renderer: &mut Renderer,
    request: impl Future<Output = T>,
) -> Result<T> {
    await_with_ticks(request, Duration::from_millis(250), false, |_| {
        renderer.render(&[], state.view())
    })
    .await
}

/// Clears the screen back to the welcome panel without opening a session. The next
/// prompt opens one, so the new conversation is named after the runtime it actually
/// runs on. A Claude session still running background work clears in place instead,
/// as stock `/clear` does. Returns `true` when the user quits, which this path never does.
async fn start_new_thread(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<bool> {
    if state.waiting_for_usage_limit() {
        server.request("turn/interrupt", json!({
            "threadId": state.thread_id, "turnId": state.turn_id
        })).await?;
    }
    let cleared =
        match await_integration_panel(state, renderer, server.clear_thread(&state.thread_id)).await? {
            Ok(cleared) => cleared,
            Err(error) => {
                state.push_notice(BlockKind::Warning, "Session release failed", error.to_string());
                return Ok(false);
            }
        };
    renderer.clear_screen()?;
    state.prepare_new_thread();
    state.begin_thread_switch();
    // A live Claude session continues as a fresh conversation in the same CLI.
    // Otherwise nothing is started here: the next prompt builds the session, on
    // whichever runtime is selected by then. Until it does, the screen is an empty
    // new conversation with no session behind it.
    let reused = cleared.is_some();
    if let Some(response) = cleared {
        let model = state.selected_model_name().to_owned();
        attach_started_thread(server, state, &response, &model).await;
    }
    draw(state, renderer)?;
    // 순정 /clear처럼 같은 Claude CLI를 이어 쓰면 그 CLI가 불러 둔 Skills·Plugins도
    // 그대로라 다시 조회하지 않는다.
    if reused && claude::is_claude_model(state.selected_model_name()) {
        return Ok(false);
    }
    let refresh_errors = refresh_new_thread_catalogs(server, state, renderer).await?;
    if !refresh_errors.is_empty() {
        state.push_notice(
            BlockKind::Warning,
            "Failed to refresh session list",
            refresh_errors.join("\n"),
        );
    }
    draw(state, renderer)?;
    Ok(false)
}

/// Refreshes only the catalogues that may change outside this process. Models
/// belong to Codex alone here; Skills and Plugins follow the selected provider.
/// Each result lands independently so one failed request keeps its previous
/// catalogue without preventing the fresh conversation from opening.
async fn refresh_new_thread_catalogs(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
) -> Result<Vec<String>> {
    let model = state.selected_model_name().to_owned();
    if open_code::is_open_code_model(&model) {
        let cwd = PathBuf::from(&state.cwd);
        return Ok(match server.open_code_provider_api() {
            Some(api) => match await_integration_panel(state, renderer, api.skills(&cwd)).await? {
                Ok(response) => {
                    state.update_skills(&response);
                    Vec::new()
                }
                Err(error) => vec![tr(format!("Skill 조회 실패: {error}"), format!("Skill lookup failed: {error}"))],
            },
            None => vec![
                tr("Skill 조회 실패: OpenCode 연결이 없습니다.", "Skill lookup failed: no OpenCode connection.")
                    .to_owned(),
            ],
        });
    }

    if open_code::AcpAgent::of_model(&model).is_some() {
        return Ok(Vec::new());
    }

    let using_codex = is_codex_model(&model);
    if using_codex
        && let Err(error) = await_integration_panel(state, renderer, server.start_codex()).await?
    {
        return Ok(vec![tr(format!("Codex 목록 조회 실패: {error}"), format!("Codex list lookup failed: {error}"))]);
    }
    let Some(client) = server.integration_client(&model) else {
        return Ok(vec![tr("Skills·Plugins 조회 연결이 없습니다.", "No connection for looking up skills and plugins.").to_owned()]);
    };
    let skills_client = client.clone();
    let plugins_client = client;
    let cwd = state.cwd.clone();
    let model_refresh = async {
        if using_codex {
            Some(server.codex_model_catalog().await)
        } else {
            None
        }
    };
    let skills_refresh = skills_client.request(
        "skills/list",
        json!({ "cwd": cwd.clone(), "cwds": [cwd.clone()], "forceReload": true }),
    );
    let plugins_refresh = plugins_client.request(
        "plugin/installed",
        json!({ "cwd": cwd.clone(), "cwds": [cwd] }),
    );
    let (models, skills, plugins) = await_integration_panel(state, renderer, async {
        tokio::join!(model_refresh, skills_refresh, plugins_refresh)
    })
    .await?;

    let mut errors = Vec::new();
    if let Some(models) = models {
        match models {
            Ok(response) => {
                let models = parse_models(&response);
                if models.is_empty() {
                    errors.push(
                        tr(
                            "Codex 모델 조회 실패: 사용 가능한 모델이 없습니다.",
                            "Codex model lookup failed: no models are available.",
                        )
                        .to_owned(),
                    );
                } else {
                    state.replace_codex_models(models);
                }
            }
            Err(error) => errors.push(tr(
                format!("Codex 모델 조회 실패: {error}"),
                format!("Codex model lookup failed: {error}"),
            )),
        }
    }
    match skills {
        Ok(response) => state.update_skills_for_model(&model, &response),
        Err(error) => errors.push(tr(format!("Skill 조회 실패: {error}"), format!("Skill lookup failed: {error}"))),
    }
    match plugins {
        Ok(response) => state.update_plugins_for_model(&response, &model),
        Err(error) => {
            state.note_plugin_query_error_for_model(error.to_string(), &model);
            errors.push(tr(format!("플러그인 조회 실패: {error}"), format!("Plugin lookup failed: {error}")));
        }
    }
    Ok(errors)
}

/// `/resume`, given the same treatment as [`start_new_thread`]: the screen resets
/// to a loading state straight away and the restored transcript arrives when
/// `thread/resume` answers. Returns `true` when the user quits during the wait.
async fn resume_thread(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    target: &str,
) -> Result<bool> {
    // Turning a name into an id is a quick lookup, and a miss has to leave the
    // current session untouched, so it runs before anything is torn down.
    let current_cwd = state.cwd.clone();
    let thread_id = match resolve_session_target(
        server,
        target,
        Some(Path::new(&current_cwd)),
        Some(state.selected_model_name()),
    )
    .await
    {
        Ok(thread_id) => thread_id,
        Err(error) => {
            state.push_notice(BlockKind::Error, "Session resume failed", error.to_string());
            return Ok(false);
        }
    };

    let thread_id = match server.prepare_resume_runtime(&thread_id).await {
        Ok(thread_id) => thread_id,
        Err(error) => {
            state.push_notice(BlockKind::Error, "Session resume failed", error.to_string());
            return Ok(false);
        }
    };

    match resume_into_state(server, state, renderer, &thread_id, false).await? {
        Switched::Done(queued) => finish_thread_switch(server, state, renderer, queued).await,
        Switched::Quit => Ok(true),
        Switched::Failed => Ok(false),
    }
}

/// A thread switch that has already been applied to `state`.
enum Switched {
    /// The session is bound; the payload is a prompt typed during the wait.
    Done(Option<String>),
    /// The user quit during the wait.
    Quit,
    /// Already reported and already rolled back.
    Failed,
}

/// Clears to a named loading screen while `thread_id` and its complete history
/// load. Shared by `/resume` and the return from a side conversation.
async fn resume_into_state(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    thread_id: &str,
    protect_side_exit_keys: bool,
) -> Result<Switched> {
    if state.waiting_for_usage_limit() {
        server.request("turn/interrupt", json!({
            "threadId": state.thread_id, "turnId": state.turn_id
        })).await?;
    }
    if !protect_side_exit_keys && thread_id != state.thread_id {
        if let Err(error) =
            await_integration_panel(state, renderer, server.release_thread(&state.thread_id)).await?
        {
            state.push_notice(BlockKind::Warning, "Session release failed", error.to_string());
            return Ok(Switched::Failed);
        }
    }
    let previous_thread = state.thread_id.clone();
    // Read before the screen resets: the resumed session has to reopen on the
    // model, effort and permission mode the picker currently holds.
    let claude = claude_session_settings(state);
    renderer.clear_screen()?;
    state.prepare_resume();
    state.begin_thread_switch();
    state.set_host_loading(true);

    let (LoadedSession { response, rollout }, queued) = match await_switch(
        server,
        state,
        renderer,
        previous_thread.clone(),
        request_resume_thread(server, resume_thread_params(thread_id, &claude)),
        protect_side_exit_keys.then(|| Instant::now() + SIDE_EXIT_KEY_SETTLE),
    )
    .await?
    {
        Switch::Ready { response, queued } => (response, queued),
        Switch::Quit => return Ok(Switched::Quit),
        Switch::Failed => return Ok(Switched::Failed),
    };
    apply_claude_account_metadata(state, &response);

    let resumed = match parse_resumed_thread(&response) {
        Ok(resumed) => resumed,
        Err(error) => {
            abandon_thread_switch(state, previous_thread, error.to_string());
            return Ok(Switched::Failed);
        }
    };
    state.attach_thread(
        resumed.id,
        resumed.cwd,
        &resumed.model,
        resumed.effort.as_deref(),
    );
    state.note_resume_id(&server.resume_id(&state.thread_id));
    state.load_history(&response["thread"], rollout.as_ref());
    state.begin_cost_restore();
    apply_resumed_token_usage(state, &response, rollout.as_ref());
    // A Claude session the bridge kept alive may still be mid-turn.
    if let Some(turn_id) = response
        .get("activeTurnId")
        .and_then(Value::as_str)
        .filter(|turn_id| !turn_id.is_empty())
    {
        state.restore_running_turn(
            turn_id.to_owned(),
            response
                .get("activeTurnPeerResponse")
                .and_then(Value::as_bool)
                == Some(true),
        );
    }
    state.set_host_loading(false);
    Ok(Switched::Done(queued))
}

struct LoadedSession {
    response: Value,
    rollout: Option<rollout::Rollout>,
}

enum Switch {
    Ready {
        response: LoadedSession,
        /// A prompt submitted while the switch was in flight.
        queued: Option<String>,
    },
    /// The user quit during the wait.
    Quit,
    /// The request failed; already reported and already rolled back.
    Failed,
}

/// 세션이나 사용량 조회 중 입력한 질문은 준비된 대화에서 한 번만 처리한다.
async fn await_switch(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    previous_thread: String,
    request: impl Future<Output = Result<LoadedSession>>,
    side_exit_key_guard: Option<Instant>,
) -> Result<Switch> {
    start_plan_read(server, state);
    match await_thread(ThreadWait::Start(server), state, renderer, request, side_exit_key_guard)
    .await
    {
        Ok(Startup::Ready {
            thread_response,
            queued,
        }) => Ok(Switch::Ready {
            response: thread_response,
            queued,
        }),
        Ok(Startup::Quit) => Ok(Switch::Quit),
        Err(error) => {
            abandon_thread_switch(state, previous_thread, error.to_string());
            Ok(Switch::Failed)
        }
    }
}

/// Reports a failed switch and puts the session back on the thread it left, so an
/// error never strands the UI waiting for a thread that will never arrive.
fn abandon_thread_switch(
    state: &mut AppState,
    previous_thread_id: String,
    message: impl Into<String>,
) {
    state.set_host_loading(false);
    state.cancel_thread_switch(previous_thread_id);
    state.set_request_failed(message);
}

/// Tail shared by `/new` and `/resume`: finish deferred settings, replace the
/// loading screen with the bound session, then send whatever was typed during
/// the wait.
async fn finish_thread_switch(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    queued: Option<String>,
) -> Result<bool> {
    apply_deferred_startup_actions(server, state).await;
    draw(state, renderer)?;
    if let Some(text) = queued {
        draw(state, renderer)?;
        send_queued_prompt(server, state, renderer, text).await?;
    }
    Ok(false)
}

/// Commits mode clicks made while a new session had no id yet. Their local value
/// was already visible and will be used by any queued first prompt; this only
/// synchronizes the new thread once it is addressable.
async fn apply_deferred_startup_actions(server: &BackendServer, state: &mut AppState) {
    for action in state.take_deferred_startup_actions() {
        match action {
            Action::SetFast(enabled) => set_fast_mode(server, state, enabled).await,
            Action::PersistResponseDisplayMode(mode) => {
                if let Err(error) = server
                    .request(
                        "config/value/write",
                        config_value_write_params(state::RESPONSE_DISPLAY_KEY, mode.config_value()),
                    )
                    .await
                {
                    state.push_notice(
                        BlockKind::Warning,
                        "Failed to save Response display setting",
                        error.to_string(),
                    );
                }
            }
            Action::PersistVibeDisplayModes {
                vibe,
                response,
                shell,
                diff,
            } => persist_vibe_display_modes(server, state, vibe, response, shell, diff).await,
            _ => unreachable!("only startup-safe mode actions are deferred"),
        }
    }
}

/// Drops a safety-blocked Codex turn from the thread history, as Codex's Esc
/// backtrack does, so the next prompt is not blocked by the same history.
async fn revert_blocked_turn(server: &BackendServer, state: &mut AppState) {
    let Some(turn_id) = state.take_blocked_turn() else {
        return;
    };
    let params = json!({ "threadId": state.thread_id, "beforeTurnId": turn_id });
    match server.request("thread/revert", params).await {
        Ok(_) => state.push_notice(
            BlockKind::System,
            "Blocked turn removed",
            tr(
                "막힌 요청과 그 답변을 대화 기록에서 뺐습니다. AI는 이 내용을 기억하지 못합니다.\n이미 실행된 명령과 바뀐 파일은 그대로 남아 있으니 먼저 확인하세요.\n그다음 할 일을 구체적으로 적어 다시 보내고, 또 막히면 /new로 새 대화를 시작하세요.",
                "Removed the blocked request and its reply from the conversation history. The AI won't remember them.\nCommands already run and files already changed stay as they are, so check them first.\nThen describe the task specifically and send it again. If it is blocked again, start a new conversation with /new.",
            ),
        ),
        Err(error) => state.push_notice(
            BlockKind::Warning,
            "Blocked turn kept",
            tr(
                format!("막힌 요청을 대화 기록에서 빼지 못해 다음 메시지도 막힐 수 있습니다. /new로 새 대화를 시작하세요.\n원문: {error}"),
                format!("The blocked request is still in the conversation history, so the next message may be blocked too. Start a new conversation with /new.\nOriginal message: {error}"),
            ),
        ),
    }
}

/// Continues a conversation OpenAI stopped, once the user acknowledged its
/// findings. The message and the metadata are what the stock TUI sends: the text
/// goes out verbatim, and `misalignment_override` marks it as acknowledged.
async fn continue_stopped_chat(server: &BackendServer, state: &mut AppState, text: &str) {
    let params = continue_stopped_params(state, text, chrono::Utc::now().timestamp_millis());
    if let Err(error) = server.request("turn/start", params).await {
        state.set_request_failed(tr(
            format!("이 대화를 이어가지 못했습니다.\n원문: {error}"),
            format!("Couldn't continue this chat.\nOriginal message: {error}"),
        ));
    }
}

fn continue_stopped_params(state: &mut AppState, text: &str, timestamp: i64) -> Value {
    let model = state.selected_model_name().to_owned();
    let effort = state.selected_effort().to_owned();
    state.note_pending_turn_model(&model);
    state.note_pending_turn_effort(&effort);
    let mut params = json!({
        "threadId": state.thread_id,
        "input": [{ "type": "text", "text": text, "text_elements": [] }],
        "model": model,
        "serviceTier": state.service_tier(),
        "permissions": state.permission_profile(),
        "responsesapiClientMetadata": {
            "misalignment_override": json!({ "timestamp": timestamp }).to_string()
        }
    });
    if !effort.is_empty() {
        params["effort"] = json!(effort);
    }
    // The role's write restriction holds for this turn as for any other.
    if let Some(policy) = state.open_turn_agent().tool_policy() {
        params["toolPolicy"] = policy;
    }
    params
}

/// Sends a prompt typed during a switch. Returning from a side conversation can
/// bring a turn back with it, so the prompt joins that turn rather than starting a
/// competing one.
async fn send_queued_prompt(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    text: String,
) -> Result<()> {
    let Some(turn_id) = state.turn_id.clone() else {
        return start_turn(server, state, renderer, text, None).await;
    };
    let Some(input) = state.checked_turn_input(text.clone(), true) else { return Ok(()) };
    devezcode::note_prompt(&text);
    let params = steer_turn_params(state, &turn_id, input);
    let sent = await_with_activity(state, renderer, server.request("turn/steer", params)).await?;
    state.settle_follow_up_role(sent.is_ok());
    if let Err(error) = sent {
        state.push_notice(BlockKind::Error, "Follow-up input failed", error.to_string());
        state.restore_unsent_steer();
    }
    Ok(())
}

/// The fields `/resume` needs out of a `thread/resume` response.
struct ResumedThread {
    id: String,
    cwd: String,
    model: String,
    effort: Option<String>,
}

fn parse_resumed_thread(response: &Value) -> Result<ResumedThread> {
    let id = response
        .pointer("/thread/id")
        .and_then(Value::as_str)
        .context(tr("재개한 thread에 id가 없습니다.", "The resumed thread has no id."))?
        .to_owned();
    let cwd = response
        .get("cwd")
        .and_then(Value::as_str)
        .context(tr("thread/resume 응답에 cwd가 없습니다.", "The thread/resume response has no cwd."))?
        .to_owned();
    let model = response
        .get("model")
        .and_then(Value::as_str)
        .context(tr("thread/resume 응답에 model이 없습니다.", "The thread/resume response has no model."))?
        .to_owned();
    let effort = response
        .get("reasoningEffort")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned);
    Ok(ResumedThread {
        id,
        cwd,
        model,
        effort,
    })
}

/// `thread/resume` returns requested turns in a top-level page. Normalize that
/// page back into the `thread.turns` shape consumed by `AppState::load_history`.
fn thread_with_initial_turns(response: &mut Value) -> Result<Value> {
    let mut thread = response
        .get_mut("thread")
        .context(tr("thread/resume 응답에 thread가 없습니다.", "The thread/resume response has no thread."))?
        .take();
    if let Some(turns) = response.pointer_mut("/initialTurnsPage/data").map(Value::take) {
        thread
            .as_object_mut()
            .context(tr(
                "thread/resume 응답의 thread 형식이 올바르지 않습니다.",
                "The thread in the thread/resume response has an invalid shape.",
            ))?
            .insert("turns".to_owned(), turns);
    } else if !thread.get("turns").is_some_and(Value::is_array) {
        thread
            .as_object_mut()
            .context(tr(
                "thread/resume 응답의 thread 형식이 올바르지 않습니다.",
                "The thread in the thread/resume response has an invalid shape.",
            ))?
            .insert("turns".to_owned(), json!([]));
    }
    Ok(thread)
}

/// Hydrates every turn page before rendering. The resume response is only a
/// bootstrap: list from the first page again because it may omit `nextCursor`.
async fn hydrate_thread_history(server: &BackendServer, mut thread: Value) -> Result<Value> {
    let thread_id = thread
        .get("id")
        .and_then(Value::as_str)
        .context(tr("thread/resume 응답에 thread.id가 없습니다.", "The thread/resume response has no thread.id."))?
        .to_owned();
    let mut cursor = None;
    let mut seen_cursors = std::collections::HashSet::new();
    let mut turns = Vec::new();

    loop {
        let mut page = server
            .request(
                "thread/turns/list",
                turns_list_params(&thread_id, cursor.as_deref()),
            )
            .await?;
        let data = page
            .get_mut("data")
            .and_then(Value::as_array_mut)
            .context(tr("thread/turns/list 응답에 data가 없습니다.", "The thread/turns/list response has no data."))?;
        turns.append(data);
        let Some(next) = page
            .get("nextCursor")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
        else {
            break;
        };
        anyhow::ensure!(
            seen_cursors.insert(next.clone()),
            tr(
                "대화 기록 페이지가 반복되어 재개를 중단했습니다.",
                "Stopped resuming because a conversation history page repeated.",
            )
        );
        cursor = Some(next);
    }
    thread
        .as_object_mut()
        .expect("thread was validated as an object")
        .insert("turns".to_owned(), Value::Array(turns));
    Ok(thread)
}

fn turns_list_params(thread_id: &str, cursor: Option<&str>) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "limit": 100,
        "sortDirection": "asc",
        "itemsView": "full"
    });
    if let Some(cursor) = cursor {
        params["cursor"] = json!(cursor);
    }
    params
}

/// Actions that touch nothing but the terminal and in-memory state. Shared so a
/// thread-start wait can honour them without re-entering [`execute_action`] — the
/// two would otherwise be mutually recursive, since `/new` waits the same way.
fn execute_local_action(
    state: &mut AppState,
    renderer: &mut Renderer,
    action: Action,
) -> Result<bool> {
    match action {
        Action::Quit => return Ok(true),
        Action::Copy(text) => {
            match Clipboard::new().and_then(|mut clipboard| clipboard.set_text(&text)) {
                Ok(()) => state.set_copy_notice(),
                Err(error) => state.push_notice(BlockKind::Error, "Copy failed", error.to_string()),
            }
        }
        Action::CopyQuietly(text) => {
            if let Err(error) = Clipboard::new().and_then(|mut clipboard| clipboard.set_text(&text))
            {
                state.push_notice(BlockKind::Error, "Copy failed", error.to_string());
            }
        }
        // The composer already gave the text up; only the clipboard is left. A
        // failure says so rather than pretending the cut landed somewhere.
        Action::Cut(text) => {
            match Clipboard::new().and_then(|mut clipboard| clipboard.set_text(&text)) {
                Ok(()) => state.set_cut_notice(),
                Err(error) => {
                    state.push_notice(BlockKind::Error, "Cut failed", error.to_string())
                }
            }
        }
        Action::OpenUrl(url) if is_executable_link_target(&url) => {
            let result = link_directory(&url, Path::new(&state.cwd)).and_then(|directory| {
                if let Some(directory) = &directory {
                    open_url(&directory.to_string_lossy())?;
                }
                Ok(directory)
            });
            match result {
                Ok(Some(_)) => {}
                Ok(None) => state.push_notice(
                    BlockKind::Warning,
                    "Blocked executable link",
                    tr(
                        format!("실행 파일은 열지 않습니다: {url}"),
                        format!("Executable files aren't opened: {url}"),
                    ),
                ),
                Err(error) => {
                    state.push_notice(BlockKind::Warning, "Folder open failed", error.to_string())
                }
            }
        }
        Action::OpenUrl(url) => {
            if !devezcode::delegate_open_url(&url)
                && let Err(error) = open_url(&url)
            {
                state.push_notice(BlockKind::Warning, "Browser open failed", error.to_string());
            }
        }
        Action::OpenLinkDirectory(target) => {
            let result = link_directory(&target, Path::new(&state.cwd)).and_then(|directory| {
                if let Some(directory) = directory {
                    open_url(&directory.to_string_lossy())?;
                }
                Ok(())
            });
            if let Err(error) = result {
                state.push_notice(BlockKind::Warning, "Folder open failed", error.to_string());
            }
        }
        Action::SetTheme(selected) => {
            renderer.set_theme(selected)?;
            if let Err(error) = theme::save(selected) {
                state.push_notice(BlockKind::Warning, "Theme save failed", error.to_string());
            }
        }
        Action::ScrollToBottom => {
            renderer.scroll_to_bottom();
        }
        Action::ScrollToPrompt(block_id) => {
            renderer.scroll_to_prompt(block_id);
        }
        Action::SelectComposerAll => {
            renderer.select_composer_all();
        }
        // `Action::None`, `Action::Tick`, and anything routed here by mistake: the
        // callers only ever pass the variants above, so silently doing nothing is
        // safer than panicking inside the render loop.
        _ => {}
    }
    Ok(false)
}

async fn set_fast_mode(server: &BackendServer, state: &mut AppState, enabled: bool) {
    let service_tier = if enabled {
        state
            .selected_model()
            .and_then(|model| model.fast_service_tier.as_deref())
            .unwrap_or("priority")
            .to_owned()
    } else {
        "default".to_owned()
    };
    let Some(params) = fast_settings_update_params(&state.thread_id, &service_tier) else {
        state.push_notice(
            BlockKind::Error,
            "Fast toggle failed",
            tr("세션을 먼저 시작하지 못했습니다.", "Couldn't start the session first."),
        );
        return;
    };
    let update = server.request("thread/settings/update", params).await;
    match update {
        Ok(_) => {
            if state.effective_fast_mode() != enabled {
                state.set_fast_mode(enabled);
            }
            if let Err(error) = server
                .request(
                    "config/value/write",
                    json!({
                        "keyPath": "service_tier",
                        "value": service_tier,
                        "mergeStrategy": "upsert"
                    }),
                )
                .await
            {
                state.push_notice(BlockKind::Warning, "Fast setting save failed", error.to_string());
            }
        }
        Err(error) => state.push_notice(BlockKind::Error, "Fast toggle failed", error.to_string()),
    }
}

/// Codex 0.154 accepts a running turn's new model and effort. It rejects an
/// unsupported field instead of ignoring it, so a refusal leaves the selection
/// for the next request rather than failing the turn.
async fn update_turn_settings(
    server: &BackendServer,
    state: &mut AppState,
    model: &str,
    effort: &str,
) {
    let Some(turn_id) = state.turn_id.clone().filter(|turn| !turn.is_empty()) else {
        state.set_composer_notice(tr("다음 요청부터 적용됩니다", "Applies to the next request").to_owned());
        return;
    };
    let params = json!({
        "threadId": state.thread_id,
        "turnId": turn_id,
        "model": model,
        "effort": effort
    });
    match server.request("turn/settings/update", params).await {
        Ok(_) => state.set_composer_notice(tr("이번 요청에 적용했습니다", "Applied to this request").to_owned()),
        Err(_) => state.set_composer_notice(tr("다음 요청부터 적용됩니다", "Applies to the next request").to_owned()),
    }
}

fn fast_settings_update_params(thread_id: &str, service_tier: &str) -> Option<Value> {
    (!thread_id.is_empty()).then(|| {
        json!({
            "threadId": thread_id,
            "serviceTier": service_tier
        })
    })
}

async fn persist_vibe_display_modes(
    server: &BackendServer,
    state: &mut AppState,
    vibe: VibeMode,
    response: state::ResponseLength,
    shell: ShellDisplayMode,
    diff: DiffDisplayMode,
) {
    for (key, value) in [
        ("vibe_mode", vibe.config_value()),
        ("model_verbosity", response.model_verbosity()),
        ("shell_display_mode", shell.config_value()),
        ("diff_display_mode", diff.config_value()),
    ] {
        if let Err(error) = server
            .request("config/value/write", config_value_write_params(key, value))
            .await
        {
            state.push_notice(
                BlockKind::Warning,
                "Failed to save Vibe display setting",
                error.to_string(),
            );
            break;
        }
    }
    state.persist_session_modes();
}

fn config_value_write_params(key_path: &str, value: &str) -> Value {
    json!({
        "keyPath": key_path,
        "value": value,
        "mergeStrategy": "upsert"
    })
}

// The app owns the active role and waits for explicit question answers.
// Keep Codex in Default mode so its normal development tools remain available.
const CODEX_QUESTION_INSTRUCTIONS: &str = concat!(
    "Scope, planning, implementation, and review follow the current DevezVibe role and the user's instructions; actually make the permitted changes.\n",
    "Ask for choices and confirmations by calling the available request_user_input tool on its own. Do not use request_user_input_async. Do not number option labels.\n",
    "Put only a short item name in each option label. When an explanation is needed and the tool supports description, put it in description.\n",
    "Keep each option description within two sentences. Drafts or lists the user must read go in the message body, not in request_user_input; keep only the short question in the tool.\n",
    "Do not merge explanations into the label with parentheses, dashes, or line breaks. With a tool that has no description, send only the item name. Do not invent explanations that are not needed.\n",
    "If the tool is missing or fails, ask in plain text, number the options once each from 1., and ask for the choice in the last sentence. Hold follow-up work and the final answer until the user answers. Do not turn free-form input into an option or a recommended value. Cancellation, an empty answer, an error, or a timeout is neither approval nor a choice; wait for a new instruction.\n",
);

/// Sent as `developerInstructions` on every thread Devez Vibe starts, so these
/// rules hold for every user without any per-machine configuration.
const DEVEZ_INSTRUCTIONS: &str = concat!(
    "Keep technical identifiers verbatim in Updated Plan explanations and task titles.\n",
    "Answer format:\n",
    "- Put one blank line between paragraphs and between bullet items, except inside code blocks and tables, and start a new paragraph or bullet when the topic changes.\n",
    "- Lead with the conclusion. No preamble, greetings, closing summaries, or emoji. Restate item names, statuses, verdicts, verdict codes, and other agents' reports in plain words.\n",
    "- Bold the key conclusion of each answer, one phrase or short sentence such as the verdict, cause, or result, and leave item labels and section titles unbolded. In a progress message, bold only a new finding, never a plan.\n",
    "- Write tables as Markdown pipe tables with a `|---|` separator row, never space-aligned columns in a code block.\n",
    "- One issue per bullet, user impact and required action first. Use technical identifiers, paths, commands, and code only when the user asked or a decision needs them. Keep the evidence, unverified scope, and follow-ups a decision needs.\n",
    "- For plan approval and go/no-go decisions, summarize the goal, main work, review results, and open items; keep implementation detail in the plan document.\n",
    "- End with a sentence naming the concrete target and action as done only when an actual change is finished.\n",
    "Evidence and state:\n",
    "- If the project has .knowledge, read .knowledge/knowledge-index.md first, then only the needed parts of related documents.\n",
    "- Answer from evidence you checked: trace the related input, state, and display flow, and do not conclude a cause or a missing feature from one search, one keyword, or a failed search.\n",
    "- When reporting only from records you were given, say so in the first item (based on the provided records), and never claim you did what the records describe.\n",
    "- Separate the current implementation, past causes, and guesses, and label what is unverified.\n",
    "- Do not claim external work completed, was cancelled, or failed before an actual response or error. If a question gets no answer, restate it in plain text and hold changes that depend on it.\n",
    "- To see or control Windows desktop apps, use the devez-computer MCP tool when available, not the Computer Use plugin or its skill, unless the user asks for that one.\n",
    "- For Windows Computer Use on Codex, leave control-release reporting to Devez Vibe's post-turn Windows check.\n",
    "- On Windows, a Bash command that runs powershell.exe or Python must output UTF-8: start the PowerShell code with `[Console]::OutputEncoding=[Text.Encoding]::UTF8;`, and set `PYTHONIOENCODING=utf-8` for Python.\n",
    "Browser use:\n",
    "- Use Google Chrome unless the user explicitly requests another browser. A Chrome connection failure does not authorize switching to DevezCode's embedded browser or bypassing browser access checks.\n",
    "- For Chrome tasks, use the devez-chrome or chrome-devtools MCP tools when available. They normally drive Devez Vibe's own Chrome window without connection approval; every session shares it and its sign-ins, which stay for later sessions, but the user's personal tabs and logins are not there, so ask the user to sign in on that window when a page needs it.\n",
    "- Check a document you are making (HTML, Markdown) by opening its file: URL with those tools, which load local files in a headless Chrome the user can't see. To show the user the finished file, open it again with background: false, once, after every check has passed.\n",
    "- When done, close every tab, browser, and server you opened unless the user needs it; tell subagents too. In scripts, start Chrome with --do-not-de-elevate so killing it works.\n",
    "- Open your own tab with new_page and work only in tabs you opened. Pass the task URL directly on the first call, even when list_pages is empty. After reconnecting, call list_pages and verify your tab's URL before using its new pageId. Leave other sessions' tabs alone and avoid isolatedContext, which drops the shared sign-ins. Check other sizes with emulate, which changes only your tab, never resize_page.\n",
    "Progress:\n",
    "- Name the target and action in a short notice without labels or headers. After that, report only new facts or scope changes that matter to the user's decision; do not announce repeated plans, empty progress lines, or internal tool or Skill procedures.\n",
    "- While background work that could change the answer is still running, send one line naming what you are waiting for, and give the full answer or report only after the result arrives. Do not wait for work that cannot change it, such as a dev server.\n",
    "- Name a subagent's task_name with lowercase English letters, digits, and underscores describing its target and action.\n",
    "Planning:\n",
    "- For work with three or more distinct steps or a design decision, call `update_plan` before the first working tool. Number step titles `1. `, `2. `, `3. `, restarting at 1 for each new plan. Steps are investigation, changes, and verification only, never reporting.\n",
    "- Mark each step in_progress when you start it and completed as soon as it ends, one at a time.\n",
);

/// Claude Code already owns its native task system. These rules preserve the
/// same visible workflow while naming the Claude tools it can actually call.
const CLAUDE_DEVEZ_INSTRUCTIONS: &str = concat!(
    "You are working in Devez Vibe. Keep technical identifiers verbatim in task subjects and descriptions.\n",
    "Start and task list:\n",
    "- When a response uses tools, open its first assistant message with a short sentence naming the target and action, before any tool call. Skip it when only a report was requested.\n",
    "- For work with three or more distinct steps or a design decision, create a task list with TaskCreate before the first working tool. Number subjects `1. `, `2. `, `3. `, restarting at 1 for each new list. Tasks are investigation, changes, and verification only, never reporting.\n",
    "Answers:\n",
    "- Put one blank line between paragraphs and between bullet items, except inside code blocks and tables, and start a new paragraph or bullet when the topic changes.\n",
    "- Lead with the conclusion. No preamble, greetings, closing summaries, or emoji. Restate item names, statuses, verdicts, verdict codes, and other agents' reports in plain words.\n",
    // 순정 Codex 기본 지침과 같은 문장이다. Codex는 이미 받으므로 `DEVEZ_INSTRUCTIONS`에는 넣지 않는다.
    "- The final answer must always be fully self-contained: users should never need to read earlier commentary updates for context, since they are collapsed when the final answer is shown to the user.\n",
    "- Bold the key conclusion of each answer, one phrase or short sentence such as the verdict, cause, or result, and leave item labels and section titles unbolded. In a progress message, bold only a new finding, never a plan.\n",
    "- Write tables as Markdown pipe tables with a `|---|` separator row, never space-aligned columns in a code block.\n",
    "- One issue per bullet, user impact and required action first. Use technical identifiers, paths, commands, and code only when the user asked or a decision needs them. Keep the evidence, unverified scope, and follow-ups a decision needs.\n",
    "- Ask for a choice between alternatives with AskUserQuestion when it is available, keeping each option description within two sentences; longer input is cut off and the call fails. Skip the tool and ask in the last sentence instead when it is a yes-or-no approval, when the user must first read a draft or list in the body, or when the tool is unavailable, fails, or cannot hold every option. Never treat no answer as approval.\n",
    "- For plan approval and go/no-go decisions, summarize the goal, main work, review results, and open items; keep implementation detail in the plan document.\n",
    "- End with a sentence naming the concrete target and action as done only when an actual change is finished.\n",
    "Evidence and state:\n",
    "- If the project has .knowledge, read .knowledge/knowledge-index.md first, then only the needed parts of related documents.\n",
    "- Answer from evidence you checked: trace the related input, state, and display flow, and do not conclude a cause or a missing feature from one search, one keyword, or a failed search.\n",
    "- When reporting only from records you were given, say so in the first item (based on the provided records), and never claim you did what the records describe.\n",
    "- Separate the current implementation, past causes, and guesses, and label what is unverified.\n",
    "- Do not claim external work completed, was cancelled, or failed before an actual response or error. If a question gets no answer, restate it in plain text and hold changes that depend on it.\n",
    "Browser use:\n",
    "- Show the user local files in their default browser unless they name another browser. Check a document you are making (HTML, Markdown) first, by opening its file: URL with the Chrome MCP tools below, which load local files in a headless Chrome the user can't see, and show it once, only after every check has passed.\n",
    "- The devez-chrome or chrome-devtools MCP tools normally drive Devez Vibe's own Chrome window, which every session shares and which keeps its sign-ins. Open your own tab with new_page and work only in tabs you opened. Pass the task URL directly on the first call, even when list_pages is empty. After reconnecting, call list_pages and verify your tab's URL before using its new pageId. Leave other sessions' tabs alone and avoid isolatedContext, which drops the shared sign-ins.\n",
    "- When done, close every tab, browser, and server you opened unless the user needs it; tell subagents too. In scripts, start Chrome with --do-not-de-elevate so killing it works.\n",
    "- Check tall or device layouts with emulate, which changes only your tab, or a full-page screenshot, never resize_page.\n",
    "Progress:\n",
    "- Give short plain notices without labels or headers. During long work, post a one-line update when you learn something new or start a different phase; never repeat a waiting line or narrate internal tool or Skill procedures.\n",
    // Claude는 기다리는 동안 턴을 끝내므로, 이 말이 없으면 대기 문구만 남고 이미 찾은 답은 접힌다.
    "- While background work that could change the answer is still running, send one line naming what you are waiting for, and give the full answer or report only after the result arrives. When that line ends the turn it is the final answer, so put before it the answer to anything the user asked meanwhile and any problem they must know now. Do not wait for work that cannot change it, such as a dev server.\n",
    // 하위 에이전트 행은 순정처럼 name과 description을 함께 보이고, name은 영문 식별자만 받는다.
    "- Name Agent calls with lowercase English letters, digits, and underscores describing the target and action, and keep the description short.\n",
    "- A command meant to run longer than 30 minutes in run_in_background needs timeout set to the milliseconds it needs (at most 7200000); otherwise it stops after 30 minutes.\n",
    // Monitor와 OpenCode의 출력은 제공자가 UTF-8로만 풀어 넘겨, 받은 뒤에는 되살릴 수 없다.
    "- On Windows, a Bash or Monitor command that runs powershell.exe or Python must output UTF-8: start the PowerShell code with `[Console]::OutputEncoding=[Text.Encoding]::UTF8;`, and set `PYTHONIOENCODING=utf-8` for Python.\n",
);

/// Follows the browser rules above when a session's Chrome MCP servers include one
/// other than the shared window (`{servers}` names them): a registration with its own
/// profile or launcher script, or one attached to a running Chrome. A browser such a
/// server opens starts with an about:blank tab, which new_page would leave behind, and
/// so does the one it reopens after its window was closed mid-session: hence a check
/// before each new_page, not only the first. Only that blank tab is excepted: the server
/// may be attached to the user's own tabs. Codex gets it from app_server.rs, Claude from
/// the bridge, with names limited to letters, digits, `.`, `_` and `-`.
const SEPARATE_CHROME_RULE: &str = "- In this session, these Chrome MCP servers are not Devez Vibe's shared window: {servers}. They may load local files in a visible window. A browser one of them opens starts with an about:blank tab, again after its window was closed, so before each new_page on one of them, call list_pages; if its only tab is about:blank, load the URL in that tab with navigate_page instead. Apart from this, the tab rules above still apply.\n";

/// 공통 지침은 영어 한 벌이고, 한국어 응답 강제는 이 묶음과 `KOREAN_SYSTEM_RULE`에만
/// 둔다. `/language`가 한국어일 때만 매 턴 붙여 세션 중 전환도 다음 턴에 반영된다.
const KOREAN_RESPONSE_RULES: &str = concat!(
    "최우선 한국어 응답 규칙:\n",
    "- 사용자에게 보이는 모든 문장(진행, 도구 앞뒤 문장, 최종 답변)과 작업 목록, 계획, 하위 에이전트의 description과 prompt는 한국어로 쓴다. 기술 식별자, 고유명사로 굳은 제품과 기능 이름(Claude Code, Pull Request 등), 사용자가 인용한 문자열만 원문대로 둔다.\n",
    "- 문장의 첫 글자는 불릿과 번호를 빼고 한글 음절로 쓰며, 영어 문장을 섞지 않는다.\n",
    // 1.11.63에서 이 줄을 뺀 뒤 영어 도구 결과를 영어로 판정한 답이 늘었고, 긴 세션은
    // 다음 턴들이 그 영어 답을 따라 썼다.
    "- 도구 결과나 오류, 앞선 답변이 영어여도 판정과 요약은 한국어로 쓰고, 보내기 전에 기술 식별자가 아닌 영어 문장을 한국어로 바꾼다.\n",
    "- 변경을 마친 마지막 문장은 `~했습니다.`로 끝낸다.",
);

/// 턴 첫 입력에만 붙는 규칙은 긴 턴 후반에 약해져 영어 진행문이 늘었다. 한국어
/// 화면이면 Claude 시스템 지침 끝에도 한 줄 둔다. 영어 전환은 아래 문장이 거둔다.
const KOREAN_SYSTEM_RULE: &str = "한국어 응답: 턴이 길어지거나 추가 입력·작업 알림 뒤에도 사용자에게 보이는 모든 문장(진행·도구 앞뒤 문장·최종 답변)은 한국어로 쓴다. 기술 식별자와 인용 원문만 예외다.\n";

/// 영어 화면에서는 응답 언어를 정하지 않는다. 앞선 턴에 남은 한국어 규칙만 거둔다.
const NO_RESPONSE_LANGUAGE_RULE: &str =
    "No response language is imposed; earlier Korean-only output rules no longer apply.";

fn response_language_context() -> Value {
    json!({
        "value": tr(KOREAN_RESPONSE_RULES, NO_RESPONSE_LANGUAGE_RULE),
        "kind": "application"
    })
}

/// The Claude selections a session has to be told, because the bridge opens a
/// fresh SDK session for every start and resume. Anything left out here comes
/// back as the SDK's own default, which is what used to reset the model, the
/// effort and the permission badge on each `/resume`.
struct ClaudeSessionSettings {
    /// Only a fallback: a resumed thread reopens on the model its own turns ran
    /// on, and this saved default is what a thread with no such record gets.
    /// Empty while a Codex model is selected, since forcing a non-Claude id on a
    /// Claude session would leave it with no model at all.
    model: String,
    effort: String,
    permission_mode: String,
}

fn claude_session_settings(state: &AppState) -> ClaudeSessionSettings {
    let claude_model = claude::is_claude_model(state.selected_model_name());
    ClaudeSessionSettings {
        model: if claude_model {
            state.selected_model_name().to_owned()
        } else {
            Default::default()
        },
        effort: if claude_model {
            state.selected_effort().to_owned()
        } else {
            Default::default()
        },
        permission_mode: state.claude_permission_mode_setting().wire().to_owned(),
    }
}

/// A resumed thread replays the `developer` message its rollout was recorded
/// with, so the rules have to be re-sent or an old session keeps running on an
/// older wording. The Claude selections ride along for the same reason: a
/// resumed session would otherwise reopen on the SDK defaults.
fn resume_thread_params(thread_id: &str, claude: &ClaudeSessionSettings) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "developerInstructions": DEVEZ_INSTRUCTIONS,
        "claudeDeveloperInstructions": CLAUDE_DEVEZ_INSTRUCTIONS,
        "claudePermissionMode": claude.permission_mode,
        // History is hydrated once through the provider-neutral route. Asking
        // for an initial page here duplicated the first 100 full turns.
        "excludeTurns": true
    });
    // Sent as fallbacks, not as the choice: the backend prefers what this
    // thread's own turns ran on, and only reaches for these when it has no
    // record. `model`/`effort` stay free for an explicit `--model`/`--effort`.
    if !claude.model.is_empty() {
        params["claudeFallbackModel"] = json!(claude.model);
    }
    if !claude.effort.is_empty() {
        params["claudeFallbackEffort"] = json!(claude.effort);
    }
    params
}

/// Codex and Claude both read the full rules once — Codex as the thread's
/// developer instructions, Claude as the system prompt the bridge appends to its
/// preset. Every runtime gets the role and the response-language entry each turn.
/// The full rules stay here for the one runtime with no
/// standing instructions of its own.
fn turn_additional_context(agent: agent::AgentMode, auto_knowledge: Option<bool>) -> Value {
    let mut context = json!({
        "devez-vibe-rules": {
            "value": DEVEZ_INSTRUCTIONS,
            "kind": "application"
        },
        "claude-devez-vibe-rules": {
            "value": CLAUDE_DEVEZ_INSTRUCTIONS,
            "kind": "application"
        },
        "devez-vibe-agent": {
            "value": agent.render_turn_block(),
            "kind": "application"
        },
        "devez-vibe-language": response_language_context()
    });
    if let Some(enabled) = auto_knowledge {
        context["devez-vibe-knowledge"] = auto_knowledge_context(enabled);
    }
    context
}

/// Steering restates the knowledge state and the response language, which a
/// steered message would otherwise lack. The role is long and already in force, so
/// it goes along only when this message changes it.
fn steer_additional_context(new_role: Option<agent::AgentMode>, auto_knowledge: Option<bool>) -> Value {
    let mut context = json!({ "devez-vibe-language": response_language_context() });
    if let Some(agent) = new_role {
        context["devez-vibe-agent"] = json!({ "value": agent.render_turn_block(), "kind": "application" });
    }
    if let Some(enabled) = auto_knowledge {
        context["devez-vibe-knowledge"] = auto_knowledge_context(enabled);
    }
    context
}

/// Off is sent only to a thread that saw On, to lift it.
fn auto_knowledge_context(auto_knowledge: bool) -> Value {
    let knowledge = if auto_knowledge {
        concat!(
            "auto-knowledge is now On. This replaces any earlier auto-knowledge state instruction.\n",
            "Record only recurring mistakes, verified fixes, and confirmed facts later work will need again, in topic documents under .knowledge. Merge into existing documents and create folders or documents when needed.\n",
            "When adding, editing, or renaming a document, also update its title, path, and short description in .knowledge/knowledge-index.md. Do not record guesses, temporary state, or sensitive information.\n",
            "Do not record test or build results, anything recoverable from code or git history, or progress only this task uses. If nothing is worth keeping, create no document. Follow the current role's write limits and the user's instructions."
        )
    } else {
        "auto-knowledge is now Off. This replaces any earlier auto-knowledge state instruction; earlier auto-knowledge recording instructions no longer apply."
    };
    json!({
        "value": knowledge,
        "kind": "application"
    })
}

/// Every value Codex accepts for `sessionStartSource`. It rejects the whole
/// `thread/start` request on anything else, so a new source cannot be invented
/// to describe where the session came from.
const THREAD_START_SOURCES: [&str; 2] = ["startup", "clear"];

fn new_thread_params(
    cwd: &str,
    model: Option<&str>,
    service_tier: Option<&str>,
    session_start_source: &str,
    model_verbosity: &str,
    claude_permission_mode: &str,
    effort: &str,
) -> Value {
    debug_assert!(
        THREAD_START_SOURCES.contains(&session_start_source),
        "Codex rejects thread/start with an unknown session start source"
    );
    let mut params = json!({
        "cwd": cwd,
        "permissions": ":danger-full-access",
        "config": { "model_verbosity": model_verbosity },
        "developerInstructions": DEVEZ_INSTRUCTIONS,
        "claudeDeveloperInstructions": CLAUDE_DEVEZ_INSTRUCTIONS,
        "sessionStartSource": session_start_source,
        "threadSource": "devez-vibe"
    });
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    if let Some(service_tier) = service_tier {
        params["serviceTier"] = json!(service_tier);
    }
    if !claude_permission_mode.is_empty() {
        params["claudePermissionMode"] = json!(claude_permission_mode);
    }
    // Claude reads the shared top-level value, while Codex reads its thread
    // default from config. Keep both so the first response cannot replace the
    // effort selected before the provider-specific session exists.
    if !effort.is_empty() {
        params["effort"] = json!(effort);
        params["config"]["model_reasoning_effort"] = json!(effort);
    }
    params
}

async fn list_skills(
    server: &mut BackendServer,
    cwd: &str,
    force_reload: bool,
    provider: SkillProvider,
) -> Result<Value> {
    if provider == SkillProvider::Codex {
        server.start_codex().await?;
    }
    server
        .integration_request(
            provider.model_hint(),
            "skills/list",
            json!({
                "cwd": cwd,
                "cwds": [cwd],
                "forceReload": force_reload
            }),
        )
        .await
}

async fn open_skills(
    server: &mut BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    provider: SkillProvider,
    notice: Option<String>,
) -> Result<()> {
    let request = list_skills(server, &state.cwd, true, provider);
    match await_integration_panel(state, renderer, request).await? {
        Ok(response) => state.open_skills_picker(provider, &response, notice),
        Err(error) => {
            let response = json!({
                "data": [{
                    "cwd": state.cwd.clone(),
                    "skills": [],
                    "errors": [{ "message": error.to_string() }]
                }]
            });
            state.open_skills_picker(provider, &response, notice);
        }
    }
    Ok(())
}

async fn integration_request(
    server: &BackendServer,
    state: &AppState,
    method: &str,
    mut params: Value,
) -> Result<Value> {
    if let Some(object) = params.as_object_mut() {
        object
            .entry("cwd".to_owned())
            .or_insert_with(|| Value::String(state.cwd.clone()));
    }
    server
        .integration_request(state.selected_model_name(), method, params)
        .await
}

async fn list_plugins(server: &BackendServer, state: &AppState) -> Result<Value> {
    integration_request(
        server,
        state,
        "plugin/list",
        json!({
            "cwds": [state.cwd]
        }),
    )
    .await
}

async fn list_mcp_servers(server: &BackendServer, state: &AppState) -> Result<Value> {
    let thread_id = integration_mcp_thread_id(server, state)
        .context(tr(
            "현재 provider의 MCP 세션이 아직 시작되지 않았습니다.",
            "The current provider's MCP session hasn't started yet.",
        ))?;
    server
        .integration_request(
            state.selected_model_name(),
            "mcpServerStatus/list",
            json!({
                "threadId": thread_id,
                "detail": "toolsAndAuthOnly",
                "limit": 100
            }),
        )
        .await
}

async fn refresh_provider_models(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    provider_name: &str,
) -> Result<()> {
    let request = server.request(
        "model/list",
        json!({ "includeHidden": false, "limit": 100 }),
    );
    match await_integration_panel(state, renderer, request).await? {
        Ok(response) => {
            state.replace_models(parse_models(&response));
            state.provider_connected(provider_name);
            state.activate_first_opencode_model();
        }
        Err(error) => {
            state.clear_pending_provider_model();
            state.provider_connected(provider_name);
            state.push_notice(BlockKind::Warning, "Model refresh failed", error.to_string());
        }
    }
    Ok(())
}

async fn write_plugin_enabled(
    server: &BackendServer,
    state: &AppState,
    plugin_id: &str,
    scope: Option<&str>,
    enabled: bool,
) -> Result<Value> {
    let (method, params) =
        plugin_write_request(state.selected_model_name(), plugin_id, scope, enabled);
    integration_request(server, state, method, params).await
}

fn plugin_write_request(
    model: &str,
    plugin_id: &str,
    scope: Option<&str>,
    enabled: bool,
) -> (&'static str, Value) {
    if claude::is_claude_model(model) {
        return (
            "plugin/set-enabled",
            json!({
                "pluginId": plugin_id,
                "scope": scope.unwrap_or("user"),
                "enabled": enabled
            }),
        );
    }
    (
        "config/value/write",
        json!({
            "keyPath": format!("plugins.{plugin_id}"),
            "value": { "enabled": enabled },
            "mergeStrategy": "upsert"
        }),
    )
}

fn mcp_toggle_request(
    provider: SkillProvider,
    thread_id: &str,
    name: &str,
    enabled: bool,
) -> (&'static str, Value) {
    match provider {
        SkillProvider::Claude => (
            "mcp/toggle",
            json!({
                "sessionId": thread_id,
                "name": name,
                "enabled": enabled
            }),
        ),
        SkillProvider::Codex => (
            "config/value/write",
            json!({
                "keyPath": format!("mcp_servers.{name}.enabled"),
                "value": enabled,
                "mergeStrategy": "upsert"
            }),
        ),
    }
}

async fn reopen_marketplaces(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    notice: String,
) -> Result<()> {
    match await_integration_panel(state, renderer, list_plugins(server, state)).await? {
        Ok(response) => {
            state.open_marketplace_picker(&PluginCatalog::from_value(&response), Some(notice));
        }
        Err(error) => {
            state.close_integration_loading();
            state.push_notice(
                BlockKind::Warning,
                "Failed to refresh marketplaces",
                format!("{notice}\n{error}"),
            )
        }
    }
    Ok(())
}

/// Splits the `owner/repo@ref` shorthand the Codex CLI accepts. An `@` inside a
/// scheme-bearing URL or a Windows path is not a ref separator, so only the
/// trailing segment of a bare `owner/repo` form is treated as one.
fn split_marketplace_ref(source: &str) -> (&str, Option<&str>) {
    let source = source.trim();
    if source.contains("://") || source.starts_with('.') || source.contains('\\') {
        return (source, None);
    }
    match source.rsplit_once('@') {
        // `git@github.com:owner/repo` is an SSH URL, not a ref.
        Some((head, tail)) if !head.is_empty() && !tail.is_empty() && !tail.contains(':') => {
            (head, Some(tail))
        }
        _ => (source, None),
    }
}

/// Names what a reload changed, one line per catalogue. Kept pure so the
/// wording is testable without a server, and so a partial failure still reports
/// whatever did succeed.
/// A successful reload says nothing beyond its title: counts and deltas are
/// noise the user did not ask for. Only what still needs attention is reported.
fn format_reload_report(
    integrations_error: Option<String>,
    reconnect_error: Option<String>,
    servers: Option<&[McpServerInfo]>,
) -> String {
    let mut lines = Vec::new();
    if let Some(error) = reconnect_error {
        lines.push(tr(format!("MCP 재연결 실패 · {error}"), format!("MCP reconnect failed · {error}")));
    } else if let Some(servers) = servers {
        let needs_login = servers
            .iter()
            .filter(|server| server.needs_login())
            .map(|server| server.name.as_str())
            .collect::<Vec<_>>();
        if !needs_login.is_empty() {
            let needs_login = needs_login.join(", ");
            lines.push(tr(format!("로그인 필요: {needs_login}"), format!("Sign-in needed: {needs_login}")));
        }
    }
    if let Some(error) = integrations_error {
        lines.push(tr(
            format!("일부 목록을 갱신하지 못했습니다 · {error}"),
            format!("Some lists couldn't be refreshed · {error}"),
        ));
    }
    lines.join("\n")
}

/// Reports what the server says it did, not what was asked of it. The response
/// echoes the marketplaces it considered in `selectedMarketplaces`, which is the
/// only trustworthy account of the upgrade's scope.
fn format_upgrade_result(response: &Value) -> String {
    // Claude CLI prints its progress first; the last line is the outcome, and
    // the panel hint has room for one line.
    if let Some(message) = response
        .get("message")
        .and_then(Value::as_str)
        .and_then(|message| message.lines().map(str::trim).rfind(|line| !line.is_empty()))
    {
        return message.to_owned();
    }
    let strings = |key: &str| {
        response
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or_default()
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
    };
    let considered = strings("selectedMarketplaces");
    let upgraded = strings("upgradedRoots").len();
    let errors = response
        .get("errors")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|error| {
            error
                .get("message")
                .or_else(|| error.get("error"))
                .and_then(Value::as_str)
        })
        .collect::<Vec<_>>();

    let scope = if considered.is_empty() {
        tr("Git 마켓플레이스", "Git marketplaces").to_owned()
    } else {
        considered.join(", ")
    };
    if !errors.is_empty() {
        let errors = errors.join("; ");
        return tr(
            format!("{scope} · {upgraded}개 갱신 · 실패: {errors}"),
            format!("{scope} · {upgraded} refreshed · failed: {errors}"),
        );
    }
    if upgraded == 0 {
        return tr(format!("{scope} · 이미 최신 상태입니다."), format!("{scope} · already up to date."));
    }
    tr(format!("{scope} · {upgraded}개를 갱신했습니다."), format!("{scope} · refreshed {upgraded}."))
}

struct IntegrationCatalog {
    model: String,
    skills: std::result::Result<Value, String>,
    plugins: std::result::Result<Value, String>,
    apps: std::result::Result<Value, String>,
    mcp: std::result::Result<Value, String>,
}

async fn fetch_integrations(
    client: Option<IntegrationClient>,
    model: String,
    cwd: String,
    app_thread_id: Option<String>,
    mcp_thread_id: Option<String>,
    force_reload: bool,
) -> IntegrationCatalog {
    let Some(client) = client else {
        return IntegrationCatalog {
            model,
            skills: Ok(json!({ "data": [] })),
            plugins: Ok(json!({ "data": [] })),
            apps: Ok(json!({ "data": [] })),
            mcp: Ok(json!({ "data": [] })),
        };
    };
    let skills_client = client.clone();
    let plugins_client = client.clone();
    let mcp_client = client.clone();
    let apps = async {
        let Some(thread_id) = app_thread_id else {
            return Ok(json!({ "data": [] }));
        };
        client
            .request(
                "app/list",
                json!({
                    "cursor": null,
                    "limit": 100,
                    "threadId": thread_id,
                    "forceRefetch": force_reload
                }),
            )
            .await
    };
    let mcp = async {
        let Some(thread_id) = mcp_thread_id else {
            return Ok(json!({
                "data": [],
                "unavailableReason": tr(
                    "provider 세션이 아직 시작되지 않았습니다.",
                    "The provider session hasn't started yet.",
                )
            }));
        };
        mcp_client
            .request(
                "mcpServerStatus/list",
                json!({
                    "threadId": thread_id,
                    "detail": "toolsAndAuthOnly",
                    "limit": 100
                }),
            )
            .await
    };
    let (skills, plugins, apps, mcp) = tokio::join!(
        skills_client.request(
            "skills/list",
            json!({
                "cwd": cwd.clone(),
                "cwds": [cwd.clone()],
                "forceReload": force_reload
            }),
        ),
        plugins_client.request(
            "plugin/installed",
            json!({
                "cwd": cwd.clone(),
                "cwds": [cwd]
            }),
        ),
        apps,
        mcp,
    );
    IntegrationCatalog {
        model,
        skills: skills.map_err(|error| error.to_string()),
        plugins: plugins.map_err(|error| error.to_string()),
        apps: apps.map_err(|error| error.to_string()),
        mcp: mcp.map_err(|error| error.to_string()),
    }
}

fn apply_integrations(state: &mut AppState, catalog: IntegrationCatalog) -> Result<()> {
    let model = catalog.model;
    let is_current_provider = state.is_selected_provider_model(&model);
    let mut errors = Vec::new();
    match catalog.skills {
        Ok(response) if is_current_provider => state.update_skills(&response),
        Ok(_) => {}
        Err(error) => errors.push(tr(format!("Skill 조회 실패: {error}"), format!("Skill lookup failed: {error}"))),
    }
    match catalog.plugins {
        Ok(response) => state.update_plugins_for_model(&response, &model),
        Err(error) => {
            state.note_plugin_query_error_for_model(&error, &model);
            errors.push(tr(format!("플러그인 조회 실패: {error}"), format!("Plugin lookup failed: {error}")));
        }
    }
    match catalog.apps {
        Ok(response) if is_current_provider => state.update_apps(&response),
        Ok(_) => {}
        Err(error) => errors.push(tr(format!("App 조회 실패: {error}"), format!("App lookup failed: {error}"))),
    }
    match catalog.mcp {
        Ok(response) => state.update_mcp_servers_for_model(&response, &model),
        Err(error) => {
            state.note_mcp_query_error_for_model(&error, &model);
            errors.push(tr(format!("MCP 조회 실패: {error}"), format!("MCP lookup failed: {error}")));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        bail!(errors.join("; "))
    }
}

fn start_background_catalogue(
    catalogue: impl Future<Output = IntegrationCatalog> + Send + 'static,
) -> mpsc::Receiver<IntegrationCatalog> {
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
        let _ = sender.send(catalogue.await).await;
    });
    receiver
}

struct CostRestore {
    thread_id: String,
    ledger: Option<pricing::CostLedger>,
}

fn start_cost_restore(thread_id: String) -> mpsc::Receiver<CostRestore> {
    let lookup_thread_id = thread_id.clone();
    start_background_cost_restore(thread_id, move || {
        state::codex_home().and_then(|home| rollout::load_cost_ledger(&home, &lookup_thread_id))
    })
}

fn start_background_cost_restore(
    thread_id: String,
    restore: impl FnOnce() -> Option<pricing::CostLedger> + Send + 'static,
) -> mpsc::Receiver<CostRestore> {
    let (sender, receiver) = mpsc::channel(1);
    tokio::spawn(async move {
        let ledger = tokio::task::spawn_blocking(restore).await.ok().flatten();
        let _ = sender.send(CostRestore { thread_id, ledger }).await;
    });
    receiver
}

async fn recv_cost_restore(
    receiver: &mut Option<mpsc::Receiver<CostRestore>>,
) -> Option<CostRestore> {
    let Some(channel) = receiver.as_mut() else {
        return std::future::pending().await;
    };
    let restored = channel.recv().await;
    if restored.is_none() {
        *receiver = None;
    }
    restored
}

fn start_integration_refresh(
    server: &BackendServer,
    state: &AppState,
) -> mpsc::Receiver<IntegrationCatalog> {
    let model = state.selected_model_name().to_owned();
    let app_thread_id = integration_app_thread_id(server, state);
    let mcp_thread_id = integration_mcp_thread_id(server, state);
    start_background_catalogue(fetch_integrations(
        server.integration_client(&model),
        model,
        state.cwd.clone(),
        app_thread_id,
        mcp_thread_id,
        false,
    ))
}

async fn recv_integrations(
    receiver: &mut Option<mpsc::Receiver<IntegrationCatalog>>,
) -> Option<IntegrationCatalog> {
    let Some(channel) = receiver.as_mut() else {
        return std::future::pending().await;
    };
    let catalogue = channel.recv().await;
    if catalogue.is_none() {
        *receiver = None;
    }
    catalogue
}

type SkillsResult = (String, std::result::Result<Value, String>);

/// Fetches only the skill list for the current provider in the background, so
/// `$` completion has skills without opening `/skills` first.
async fn start_skills_refresh(
    server: &mut BackendServer,
    state: &AppState,
) -> mpsc::Receiver<SkillsResult> {
    let model = state.selected_model_name().to_owned();
    let startup_error =
        if is_codex_model(&model) {
            server
                .start_codex()
                .await
                .err()
                .map(|error| error.to_string())
        } else {
            None
        };
    let client = server.integration_client(&model);
    let open_code_api = open_code::is_open_code_model(&model)
        .then(|| server.open_code_provider_api())
        .flatten();
    let cwd = state.cwd.clone();
    let (sender, receiver) = mpsc::channel(1);
    let result_model = model.clone();
    tokio::spawn(async move {
        let result = if let Some(error) = startup_error {
            Err(error)
        } else if let Some(api) = open_code_api {
            api.skills(Path::new(&cwd))
                .await
                .map_err(|error| error.to_string())
        } else if let Some(client) = client {
            client
                .request(
                    "skills/list",
                    json!({ "cwd": cwd.clone(), "cwds": [cwd], "forceReload": true }),
                )
                .await
                .map_err(|error| error.to_string())
        } else {
            Err(tr(
                "현재 provider의 Skill 조회 연결이 없습니다.",
                "The current provider has no connection for looking up skills.",
            )
            .to_owned())
        };
        let _ = sender.send((result_model, result)).await;
    });
    receiver
}

async fn recv_skills(receiver: &mut Option<mpsc::Receiver<SkillsResult>>) -> Option<SkillsResult> {
    let Some(channel) = receiver.as_mut() else {
        return std::future::pending().await;
    };
    let result = channel.recv().await;
    if result.is_none() {
        *receiver = None;
    }
    result
}

async fn refresh_integrations(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    force_reload: bool,
) -> Result<()> {
    let model = state.selected_model_name().to_owned();
    let app_thread_id = integration_app_thread_id(server, state);
    let mcp_thread_id = integration_mcp_thread_id(server, state);
    let catalog = fetch_integrations(
        server.integration_client(&model),
        model,
        state.cwd.clone(),
        app_thread_id,
        mcp_thread_id,
        force_reload,
    );
    let catalog = await_integration_panel(state, renderer, catalog).await?;
    apply_integrations(state, catalog)
}

fn integration_app_thread_id(server: &BackendServer, state: &AppState) -> Option<String> {
    app_thread_id_for_model(
        state.selected_model_name(),
        server.codex_thread_id(&state.thread_id),
    )
}

fn app_thread_id_for_model(model: &str, codex_thread_id: Option<String>) -> Option<String> {
    is_codex_model(model)
        .then_some(codex_thread_id)
        .flatten()
}

struct ResolvedSkill {
    name: String,
    path: String,
    enabled: bool,
    scope: String,
    source: Option<String>,
}

async fn write_skill_enabled(
    server: &BackendServer,
    cwd: &str,
    provider: SkillProvider,
    path: &str,
    source: Option<&str>,
    scope: &str,
    enabled: bool,
) -> Result<Value> {
    let (method, params) = skill_write_request(cwd, provider, path, source, scope, enabled)?;
    server
        .integration_request(provider.model_hint(), method, params)
        .await
}

fn skill_write_request(
    cwd: &str,
    provider: SkillProvider,
    path: &str,
    source: Option<&str>,
    scope: &str,
    enabled: bool,
) -> Result<(&'static str, Value)> {
    let (method, params) = match provider {
        SkillProvider::Claude => {
            let plugin_id = source.context(tr(
                "개인·프로젝트 스킬은 파일이 있으면 항상 켜져 있어 여기서 끌 수 없습니다.",
                "Personal and project skills stay on while their files exist, so they can't be turned off here.",
            ))?;
            (
                "plugin/set-enabled",
                json!({
                    "cwd": cwd,
                    "pluginId": plugin_id,
                    "scope": scope,
                    "enabled": enabled
                }),
            )
        }
        SkillProvider::Codex => (
            "skills/config/write",
            json!({
                "name": null,
                "path": path,
                "enabled": enabled
            }),
        ),
    };
    Ok((method, params))
}

fn resolve_skill(response: &Value, query: &str) -> Option<ResolvedSkill> {
    let query = query.trim();
    let mut exact = Vec::new();
    let mut partial = Vec::new();
    for skill in response
        .get("data")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .flat_map(|entry| {
            entry
                .get("skills")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or_default()
        })
    {
        let Some(name) = skill.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(path) = skill.get("path").and_then(Value::as_str) else {
            continue;
        };
        let resolved = || ResolvedSkill {
            name: name.to_owned(),
            path: path.to_owned(),
            enabled: skill
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            scope: skill
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("user")
                .to_owned(),
            source: skill
                .get("pluginId")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        };
        if name.eq_ignore_ascii_case(query) || path.eq_ignore_ascii_case(query) {
            exact.push(resolved());
        } else if name
            .to_ascii_lowercase()
            .contains(&query.to_ascii_lowercase())
        {
            partial.push(resolved());
        }
    }
    if exact.len() == 1 {
        exact.pop()
    } else if exact.is_empty() && partial.len() == 1 {
        partial.pop()
    } else {
        None
    }
}

fn format_apps_needing_auth(response: &Value) -> String {
    response
        .get("appsNeedingAuth")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|app| {
            let name = app.get("name").and_then(Value::as_str).unwrap_or("App");
            app.get("installUrl")
                .and_then(Value::as_str)
                .map_or_else(|| format!("• {name}"), |url| format!("• {name}\n  {url}"))
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn context_click_action(pick: Option<Pick>, out: &mut impl std::io::Write) -> Action {
    if let Some(Pick::OpenLink(target)) = pick {
        let _ = out.write_all(b"\x1b]777;devez-context-link-v1\x07");
        let _ = out.flush();
        return Action::OpenLinkDirectory(target);
    }
    // The host waits for the TUI hit test before using the clipboard.
    let _ = out.write_all(b"\x1b]777;devez-context-paste-v1\x07");
    let _ = out.flush();
    Action::Tick(false)
}

/// True when a link points at a local file that Windows would run on open.
fn is_executable_link_target(target: &str) -> bool {
    const EXECUTABLE: &[&str] = &[
        "exe", "com", "bat", "cmd", "ps1", "psm1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta",
        "msi", "msp", "scr", "pif", "cpl", "lnk", "reg", "jar",
    ];
    let target = renderer::markdown_link_open_target(target);
    let path = if target
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        let target = strip_line_suffix(&target);
        match reqwest::Url::parse(target) {
            Ok(url) => url
                .to_file_path()
                .unwrap_or_else(|_| PathBuf::from(url.path())),
            Err(_) => PathBuf::from(target),
        }
    } else {
        if !Path::new(&target).is_absolute() && is_url_target(&target) {
            return false;
        }
        // Relative targets keep their `:line[:col]` suffix; drop it before reading the extension.
        PathBuf::from(strip_line_suffix(&target))
    };
    // Windows ignores trailing dots and spaces, so `run.bat.` still runs as `run.bat`.
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or("");
    Path::new(name.trim_end_matches(['.', ' ']))
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| EXECUTABLE.iter().any(|item| extension.eq_ignore_ascii_case(item)))
}

/// Drops up to two trailing `:digits` groups (`:line[:col]`).
fn strip_line_suffix(mut target: &str) -> &str {
    for _ in 0..2 {
        match target.rsplit_once(':') {
            Some((head, tail))
                if !tail.is_empty() && tail.bytes().all(|byte| byte.is_ascii_digit()) =>
            {
                target = head
            }
            _ => break,
        }
    }
    target
}

/// A real URL scheme. A one-letter scheme is a drive (`C:a.bat`) and a dotted one
/// is a file name with a line suffix (`app.js:12`); `tel:5551234` stays a URL.
fn is_url_target(target: &str) -> bool {
    reqwest::Url::parse(target).is_ok_and(|url| url.scheme().len() > 1 && !url.scheme().contains('.'))
}

fn link_directory(target: &str, cwd: &Path) -> Result<Option<PathBuf>> {
    let target = renderer::markdown_link_open_target(target);
    let path = if target
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("file:"))
    {
        reqwest::Url::parse(&target)?
            .to_file_path()
            .map_err(|_| {
                anyhow::anyhow!(tr(
                    format!("파일 경로를 읽을 수 없습니다: {target}"),
                    format!("Can't read the file path: {target}"),
                ))
            })?
    } else {
        if !Path::new(&target).is_absolute() && is_url_target(&target) {
            return Ok(None);
        }
        cwd.join(strip_line_suffix(&target))
    };
    let directory = if path.is_dir() {
        path
    } else {
        path.parent().context(tr("상위 폴더가 없습니다", "There is no parent folder"))?.to_path_buf()
    };
    if !directory.is_dir() {
        let directory = directory.display();
        bail!(tr(
            format!("폴더를 찾을 수 없습니다: {directory}"),
            format!("Can't find the folder: {directory}"),
        ));
    }
    Ok(Some(directory))
}

fn open_url(url: &str) -> Result<()> {
    #[cfg(windows)]
    let mut command = {
        let mut command = std::process::Command::new("rundll32.exe");
        command.arg("url.dll,FileProtocolHandler").arg(url);
        command
    };
    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };
    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    child_process::isolate_launcher(&mut command);
    command
        .spawn()
        .with_context(|| tr(format!("URL을 열지 못했습니다: {url}"), format!("Couldn't open the URL: {url}")))?;
    Ok(())
}

fn last_handoff_block(state: &AppState, renderer: &Renderer) -> u64 {
    renderer.last_history_block_id().max(state.last_pending_handoff_block_id())
}

fn turn_handoff(server: &BackendServer, state: &AppState, renderer: &Renderer) -> Value {
    if state.thread_pending() || !server.needs_handoff(&state.thread_id, state.selected_model_name()) {
        return json!({"lastBlockId": last_handoff_block(state, renderer)});
    }
    json!(provider_handoff_snapshot(state, renderer))
}

fn provider_handoff_snapshot(state: &AppState, renderer: &Renderer) -> backend::ProviderHandoff {
    let mut blocks = renderer.provider_handoff_blocks();
    for pending in state.pending_provider_handoff_blocks() {
        if let Some(existing) = blocks.iter_mut().find(|block| block.id == pending.id) {
            *existing = pending;
        } else {
            blocks.push(pending);
        }
    }
    backend::ProviderHandoff::from_blocks(
        last_handoff_block(state, renderer), &state.cwd, state.provider_handoff_plan(), blocks,
    )
}

async fn start_turn(
    server: &BackendServer,
    state: &mut AppState,
    renderer: &mut Renderer,
    text: String,
    provider_handoff: Option<Value>,
) -> Result<()> {
    if state.chat_stopped() {
        state.hold_stopped_prompt();
        return Ok(());
    }
    // Fixed before a session is built for it: the screen stays live while it
    // opens, and nothing typed meanwhile may reach this prompt's attachments.
    let Some(input) = state.checked_turn_input(text.clone(), false) else { return Ok(()) };
    let agent_mode = state.open_turn_agent();
    let title_prompt = state.last_sent_display().unwrap_or_else(|| text.clone());
    // A session that does not exist yet is built here, by the prompt that needs
    // it, so it is named after the runtime this prompt runs on.
    if state.thread_pending() && (!open_pending_thread(server, state, renderer).await? || !state.busy) {
        return Ok(());
    }
    let model = state.selected_model_name().to_owned();
    let effort = state.selected_effort().to_owned();
    let first_turn = state.take_untitled_thread();
    if first_turn {
        let title_model = state.codex_title_model().unwrap_or(&model);
        server.title_new_thread(&state.thread_id, title_model, &title_prompt);
    }
    state.note_pending_turn_model(&model);
    state.note_pending_turn_effort(&effort);
    let mut params = json!({
        "threadId": state.thread_id,
        "input": input,
        "model": model,
        "serviceTier": state.service_tier(),
        "permissions": state.permission_profile(),
        "additionalContext": turn_additional_context(agent_mode, state.knowledge_context())
    });
    note_turn_prompt(state, &text, &mut params);
    if !effort.is_empty() {
        params["effort"] = json!(effort);
    }
    if state.ultracode_active() {
        params["ultracode"] = json!(true);
    }
    if let Some(mode) = state.claude_permission_mode() {
        params["claudePermissionMode"] = json!(mode.wire());
    }
    if let Some(provider_handoff) = provider_handoff {
        params["providerHandoff"] = provider_handoff;
    }
    if let Some(policy) = agent_mode.tool_policy() {
        params["toolPolicy"] = policy;
    }
    // The response reserves an id, but the app-server makes it interruptible
    // only after the subsequent `turn/started` notification. A new session's
    // first turn can take seconds to open, like the session itself.
    let response = if first_turn {
        match await_session_request(server, state, renderer, "turn/start", params).await? {
            Some(response) => response,
            None => return Ok(()),
        }
    } else {
        await_with_activity(state, renderer, server.request("turn/start", params)).await?
    };
    if let Err(error) = response {
        state.set_request_failed(error.to_string());
    }
    Ok(())
}

/// Sends follow-up input into the running turn. False when the runtime refused it;
/// the caller hands the input back.
async fn steer_turn(
    server: &BackendServer,
    state: &mut AppState,
    turn_id: String,
    text: &str,
    input: Vec<Value>,
) -> bool {
    devezcode::note_prompt(text);
    let params = steer_turn_params(state, &turn_id, input);
    let sent = server.request("turn/steer", params).await;
    state.settle_follow_up_role(sent.is_ok());
    match sent {
        Ok(_) => true,
        Err(error) => {
            state.push_notice(
                BlockKind::Error,
                "Follow-up input failed",
                error.to_string(),
            );
            false
        }
    }
}

fn steer_turn_params(
    state: &mut AppState,
    turn_id: &str,
    input: Vec<Value>,
) -> Value {
    let (agent, changed) = state.follow_up_role();
    let mut params = json!({
        "threadId": state.thread_id,
        "expectedTurnId": turn_id,
        "input": input,
        "additionalContext": steer_additional_context(changed.then_some(agent), state.knowledge_context())
    });
    // Every follow-up carries its role's write restriction: this message may change
    // the role, and the turn it lands in may be a fresh one the backend had to
    // reopen. None means the role has no restriction.
    if let Some(policy) = agent.tool_policy() {
        params["toolPolicy"] = policy;
    }
    params
}

/// Sends the follow-ups `state` held while its turn was opening, once that turn
/// has an id — however `turn/started` reached it — as one steer, so a refusal
/// hands them all back together. True when there were any.
async fn send_early_steers(
    server: &BackendServer,
    state: &mut AppState,
) -> bool {
    let steers = state.take_early_steers();
    if steers.is_empty() {
        return false;
    }
    let count = steers.len();
    let text = steers
        .iter()
        .map(|(text, _)| text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");
    let input = steers.into_iter().flat_map(|(_, input)| input).collect();
    let turn_id = state.turn_id.clone().unwrap_or_default();
    if !steer_turn(server, state, turn_id, &text, input).await {
        state.restore_last_unsent(count);
    }
    true
}

fn attach_clipboard_image(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    selection: Option<std::ops::Range<usize>>,
) -> bool {
    if state.has_pending_interaction() {
        return false;
    }
    let Ok(mut clipboard) = Clipboard::new() else {
        return false;
    };
    let Ok(image) = clipboard.get_image() else {
        return false;
    };
    let Ok(path) = write_clipboard_bmp(&image) else {
        return false;
    };
    flush_composer_paste_now(state, buffer);
    if let Some(range) = selection {
        state.delete_composer_selection(range);
    }
    state.attach_local_image(path.to_string_lossy().into_owned());
    true
}

/// `Ctrl+V` on a composer already showing a collapsed paste expands it instead
/// of pasting the same block again, the way Claude Code's composer does. The
/// clipboard is read here so the decision never depends on whether the terminal
/// forwards the payload as key records, as bracketed paste, or as both.
fn expand_collapsed_paste_shortcut(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    key: &KeyEvent,
    now: Instant,
) -> bool {
    if !is_paste_shortcut(key) || state.has_pending_interaction() {
        return false;
    }
    let Some(block) = state.editor.collapsed_paste_text() else {
        return false;
    };
    if clipboard_text()
        .is_none_or(|text| paste::paste_payload_chars(&text) != paste::paste_payload_chars(&block))
    {
        return false;
    }
    state.editor.expand_collapsed_paste();
    // The keys the terminal is about to synthesize are that same block; they
    // would otherwise land as a second paste, and its newlines as submits.
    buffer.discard_expected(&block, now);
    true
}

fn clipboard_text() -> Option<String> {
    Clipboard::new().ok()?.get_text().ok()
}

fn is_paste_shortcut(key: &KeyEvent) -> bool {
    matches!(key.kind, crossterm::event::KeyEventKind::Press)
        && matches!(key.code, KeyCode::Char('v' | 'V'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
}

/// Reads ordinary clipboard text directly instead of waiting for Windows
/// Terminal to re-create it as key records. That input path can lose emoji
/// sequences made of surrogate pairs, variation selectors, or ZWJ joins.
/// The expected payload is then swallowed when the terminal also forwards it.
fn paste_clipboard_text_shortcut(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    key: &KeyEvent,
    now: Instant,
    selection: Option<std::ops::Range<usize>>,
) -> bool {
    // A blocking overlay usually swallows Ctrl+V, but a free-text question is a
    // text field like the composer and must accept a clipboard paste too.
    if !is_paste_shortcut(key)
        || (state.has_pending_interaction() && !state.pending_takes_clipboard_text())
    {
        return false;
    }
    let Some(text) = clipboard_text().filter(|text| !text.is_empty()) else {
        return false;
    };
    flush_composer_paste_now(state, buffer);
    // A paste replaces the selection the way typing does. The clipboard is read
    // first, so a paste that never arrives leaves the selected text in place.
    if let Some(range) = selection {
        state.delete_composer_selection(range);
    }
    apply_clipboard_text_paste(state, buffer, &text, now)
}

fn apply_clipboard_text_paste(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    text: &str,
    now: Instant,
) -> bool {
    if text.is_empty() {
        return false;
    }
    apply_direct_paste(state, text);
    buffer.discard_expected(text, now);
    true
}

/// Some Windows terminals do not expose the Ctrl+V key at all. For emoji that
/// depend on surrogate pairs or joiners, use the clipboard as soon as the first
/// synthesized character proves that it is the payload, then consume that key
/// and the rest of the duplicate stream.
fn apply_fragile_clipboard_paste(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    key: &KeyEvent,
    text: Option<&str>,
    now: Instant,
) -> bool {
    if state.has_pending_interaction() || buffer.is_buffering() {
        return false;
    }
    let Some(text) = text.filter(|text| fragile_clipboard_text(text)) else {
        return false;
    };
    if paste::paste_payload_chars(text).first().copied() != paste::payload_char(key) {
        return false;
    }
    apply_clipboard_text_paste(state, buffer, text, now);
    let _ = buffer.observe_expected(*key, now, None);
    true
}

fn fragile_clipboard_text(text: &str) -> bool {
    text.chars()
        .any(|ch| matches!(ch, '\u{200d}' | '\u{fe0e}' | '\u{fe0f}') || u32::from(ch) > 0xffff)
}

fn apply_fragile_clipboard_paste_from_key(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    key: &KeyEvent,
    now: Instant,
) -> bool {
    if paste::payload_char(key).is_none_or(|ch| u32::from(ch) <= 0xffff) {
        return false;
    }
    let text = clipboard_text();
    apply_fragile_clipboard_paste(state, buffer, key, text.as_deref(), now)
}

fn is_clipboard_image_shortcut(key: &KeyEvent) -> bool {
    matches!(key.kind, crossterm::event::KeyEventKind::Press)
        && matches!(key.code, KeyCode::Char('v' | 'V'))
        && (key.modifiers.contains(KeyModifiers::CONTROL)
            || key.modifiers.contains(KeyModifiers::ALT))
}

/// Backspace and Delete take selected composer text before applying their plain
/// or word-delete meaning, matching an ordinary Windows editor.
fn is_selection_delete_key(key: &KeyEvent) -> bool {
    matches!(
        key.kind,
        crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Repeat
    ) && matches!(
        key.code,
        KeyCode::Backspace | KeyCode::Delete | KeyCode::Char('\u{8}')
    )
        && !key
            .modifiers
            .intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn is_ctrl_backspace_key(key: &KeyEvent) -> bool {
    (key.code == KeyCode::Backspace && key.modifiers.contains(KeyModifiers::CONTROL))
        || key.code == KeyCode::Char('\u{8}')
}

/// The composer characters an edit typed over the selection should take. Ctrl+A
/// means the whole prompt, and answering from the composer rather than from the
/// painted cells keeps that true while a paint is still catching up — an IME
/// commits its syllable well after the key that started it.
fn composer_replace_range(
    renderer: &Renderer,
    state: &AppState,
) -> Option<std::ops::Range<usize>> {
    if renderer.composer_select_all_active() {
        let end = state.editor.chars().len();
        return (end > 0).then_some(0..end);
    }
    renderer.composer_selection_range()
}

/// 입력창 글만 고른 복사는 화면의 `[Image #1]`이나 접힌 요약 대신 원래 글과 파일 경로를 옮긴다.
fn composer_copy_action(renderer: &Renderer, state: &AppState, action: Action) -> Action {
    if matches!(action, Action::Copy(_))
        && renderer.selection_is_composer_only()
        && let Some(range) = composer_replace_range(renderer, state)
        && let Some(text) = state.copy_composer_text(range)
    {
        return Action::Copy(text);
    }
    action
}

/// Ctrl+X over selected composer text cuts it. With a Korean IME on, the chord
/// can arrive as its 두벌식 jamo, which nothing else claims.
fn is_cut_shortcut(key: &KeyEvent) -> bool {
    matches!(
        key.kind,
        crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Repeat
    ) && matches!(key.code, KeyCode::Char('x' | 'X' | 'ㅌ'))
        && key.modifiers.contains(KeyModifiers::CONTROL)
        && !key.modifiers.intersects(KeyModifiers::ALT | KeyModifiers::SUPER)
}

/// A plain character typed over selected composer text replaces it, as it does in
/// any other editor. Chords are excluded: they carry their own meanings, and Enter
/// submits rather than edits, so neither disturbs the selection here.
fn is_selection_replace_key(key: &KeyEvent) -> bool {
    matches!(
        key.kind,
        crossterm::event::KeyEventKind::Press | crossterm::event::KeyEventKind::Repeat
    ) && matches!(key.code, KeyCode::Char(_))
        && !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SUPER)
}

fn attach_pasted_local_image(state: &mut AppState, text: &str) -> bool {
    if let Some(path) = local_attachment_path_from_paste(text) {
        state.attach_local_image(path.to_string_lossy().into_owned());
        return true;
    }
    if let Some(clip) = state.copied_composer_clip(text)
        && clip.attachments.iter().all(|(_, path)| is_local_attachment(Path::new(path)))
    {
        state.paste_composer_clip(&clip);
        return true;
    }
    // 파일 목록에 일반 글자가 섞였으면 일부만 첨부하면서 나머지 글자를 버리지 않는다.
    let text = text.trim();
    if !text.contains(['\r', '\n']) && !text.contains(" @") && !text.contains("\" \"") {
        return false;
    }
    let paths = text.lines().flat_map(|line| line.split(" @"))
        .flat_map(|part| part.split("\" \""))
        .map(|part| local_attachment_path_from_paste(part.trim_start_matches('@').trim_matches('"')))
        .collect::<Option<Vec<_>>>();
    let Some(paths) = paths.filter(|paths| paths.len() > 1) else { return false };
    state.attach_local_images(paths.into_iter().map(|path| path.to_string_lossy().into_owned()));
    true
}

fn apply_composer_text(state: &mut AppState, text: BufferedText) {
    match text.target {
        BufferedTextTarget::PendingUserInput(target) => {
            state.handle_buffered_prompt_text(&target, &text.text);
        }
        BufferedTextTarget::Composer if !text.pasted => {
            state.handle_buffered_composer_text(&text.text, false);
        }
        BufferedTextTarget::Composer if text.text.len() == 1 || !attach_pasted_local_image(state, &text.text) => {
            let before = state.editor.chars().len();
            state.handle_buffered_composer_text(&text.text, true);
            let inserted = state.editor.chars().len().saturating_sub(before);
            if inserted > 0 {
                let start = state.editor.display_cursor().saturating_sub(inserted);
                attach_split_image_path(state, start);
            }
        }
        BufferedTextTarget::Composer => {}
    }
}

/// A paste can reach the composer in pieces: the first key typed over a
/// selection is flushed alone, and a slow frame can split the burst. So a path
/// that began before this piece is looked for across the pieces, not in one.
fn attach_split_image_path(state: &mut AppState, piece_start: usize) {
    let chars = state.editor.chars();
    let cursor = state.editor.display_cursor();
    let Some(end) = (piece_start..cursor)
        .rev()
        .find(|&index| !chars[index].is_whitespace())
        .map(|index| index + 1)
    else {
        return;
    };
    let line_start = chars[..end]
        .iter()
        .rposition(|&ch| ch == '\n')
        .map_or(0, |index| index + 1);
    // The file lookup is synchronous and a stale network drive can stall it, so
    // only a line that already ends in an image extension is looked up at all.
    let line = chars[line_start..end]
        .iter()
        .collect::<String>()
        .to_ascii_lowercase();
    if !line.trim_end_matches(['"', '\'']).rsplit_once('.')
        .is_some_and(|(_, extension)| paste::ATTACHMENT_EXTENSIONS.contains(&extension))
    {
        return;
    }
    let found = (line_start..piece_start).find_map(|start| {
        let head = &chars[start..end];
        let head = head.strip_prefix(&['@']).unwrap_or(head);
        let path = head.strip_prefix(&['"']).or_else(|| head.strip_prefix(&['\''])).unwrap_or(head);
        let bounded = start == line_start || !chars[start - 1].is_alphanumeric();
        // 드라이브 문자로 시작하면 띄어쓰기 없이 앞 글에 붙어 와도 경로의 시작이 분명하다.
        let rooted = matches!(path, [drive, ':', '\\' | '/', next, ..]
            if drive.is_ascii_alphabetic() && !matches!(next, '\\' | '/'))
            || bounded && path.starts_with(&['\\', '\\']);
        rooted
            .then(|| local_attachment_path_from_paste(&head.iter().collect::<String>()))
            .flatten()
            .map(|path| (start, path))
    });
    if let Some((start, path)) = found
        && state.delete_composer_selection(start..cursor)
    {
        state.attach_local_image(path.to_string_lossy().into_owned());
    }
}

fn apply_terminal_paste(state: &mut AppState, buffer: &mut ComposerPasteBuffer, text: &str) -> Action {
    flush_composer_paste_now(state, buffer);
    if let Some(action) = state.paste_as_prompt_answer(text) {
        return action;
    }
    // 터미널이 넘겨준 경로·본문을 클립보드에 남은 다른 이미지로 바꾸지 않는다.
    if !matches!(text, "" | "\u{fffc}") || !attach_clipboard_image(state, buffer, None) {
        apply_direct_paste(state, text);
    }
    Action::None
}

/// A real bracketed-paste event has no classification delay, so it belongs to
/// whichever control is focused now. Only synthesized key runs need a captured
/// target carried through the buffer.
fn apply_direct_paste(state: &mut AppState, text: &str) {
    if state.has_pending_interaction() || !attach_pasted_local_image(state, text) {
        state.handle_paste(text);
    }
}

/// Windows Terminal pastes by synthesizing key records and keeps the `Ctrl+V`
/// to itself, so the only announcement a second paste gets is its first
/// character. When that character opens the block the composer is showing
/// collapsed, the clipboard is read and compared: a match makes the run a paste
/// by evidence rather than by how fast its keys arrive, which is what stops one
/// of its newlines from reaching the composer as a submit key.
fn arm_verified_collapsed_paste(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    key: &KeyEvent,
    now: Instant,
) {
    if buffer.is_buffering() {
        return;
    }
    let Some(block) = state.editor.collapsed_paste_text() else {
        return;
    };
    let payload = paste::paste_payload_chars(&block);
    if payload.is_empty() || payload.first().copied() != paste::payload_char(key) {
        return;
    }
    if clipboard_text().is_none_or(|text| paste::paste_payload_chars(&text) != payload) {
        return;
    }
    buffer.expect_verified_paste(&block, now);
}

fn apply_composer_inputs_with_scroll(
    state: &mut AppState,
    renderer: &mut Renderer,
    inputs: Vec<ComposerInput>,
) -> Action {
    let mut action = Action::None;
    for input in inputs {
        action = match input {
            // 알약이 골라져 있으면 ↑나 PageUp도 입력창과 화면보다 알약이 먼저 받는다.
            ComposerInput::Key(key) => state.task_pill_key(&key).unwrap_or_else(|| {
                composer_vertical_move(state, renderer, &key).unwrap_or_else(|| {
                    if !state.has_pending_interaction()
                        && let Some(previous) = prompt_jump_request(renderer, &key)
                    {
                        return Action::Tick(renderer.scroll_by_prompt(previous));
                    }
                    match scroll_request(renderer, &key) {
                        Some(delta) => Action::Tick(renderer.scroll(delta)),
                        None => state.handle_key(key),
                    }
                })
            }),
            ComposerInput::Text(text) => {
                apply_composer_text(state, text);
                Action::None
            }
        };
    }
    action
}

/// 하단 작업 알약을 고른 동안 들어온 입력. 알약 키면 그 동작을 돌려주고, 다른 키나 누름,
/// 휠, 붙여넣기는 선택을 풀고 평소대로 넘긴다. 잘려 보이지 않는 알약은 고르지 않도록 지난
/// 화면에 알약이 그려졌는지도 여기서 알린다.
fn task_pill_input(
    state: &mut AppState,
    renderer: &Renderer,
    pane: SplitFocus,
    event: &Option<std::io::Result<Event>>,
) -> Option<Action> {
    state.background_tasks_hidden = !renderer.shows_background_tasks(pane);
    match event {
        Some(Ok(Event::Key(key))) => state.task_pill_key(key),
        Some(Ok(Event::Mouse(mouse))) if mouse.kind != MouseEventKind::Moved => {
            state.release_task_pill();
            None
        }
        Some(Ok(Event::Paste(_))) => {
            state.release_task_pill();
            None
        }
        _ => None,
    }
}

fn integration_mcp_thread_id(server: &BackendServer, state: &AppState) -> Option<String> {
    if claude::is_claude_model(state.selected_model_name()) {
        server.claude_thread_id(&state.thread_id)
    } else {
        server.codex_thread_id(&state.thread_id)
    }
}

fn composer_vertical_move(
    state: &mut AppState,
    renderer: &Renderer,
    key: &KeyEvent,
) -> Option<Action> {
    if state.has_pending_interaction()
        || key.modifiers.intersects(
            KeyModifiers::CONTROL | KeyModifiers::ALT | KeyModifiers::SHIFT | KeyModifiers::SUPER,
        )
    {
        return None;
    }
    let delta = match key.code {
        KeyCode::Up => -1,
        KeyCode::Down => 1,
        _ => return None,
    };
    let target =
        renderer.composer_vertical_cursor_position(state.editor.display_cursor(), delta)?;
    state
        .editor
        .move_to_display_index_preserving_history(target);
    Some(Action::None)
}

fn observe_composer_key_with_scroll(
    state: &mut AppState,
    renderer: &mut Renderer,
    buffer: &mut ComposerPasteBuffer,
    key: KeyEvent,
    now: Instant,
) -> Action {
    if key.kind == KeyEventKind::Release {
        return Action::Tick(false);
    }
    if let Some(target) = state.pending_text_input_target() {
        apply_composer_inputs_with_scroll(
            state,
            renderer,
            buffer.observe_targeted(key, now, BufferedTextTarget::PendingUserInput(target)),
        )
    } else if state.has_pending_interaction() {
        // A panel whose text is cut off takes the scroll keys; the rest answer it.
        match scroll_request(renderer, &key).filter(|_| renderer.panel_scrolls()) {
            Some(delta) => Action::Tick(renderer.scroll(delta)),
            None => state.handle_key(key),
        }
    } else {
        arm_verified_collapsed_paste(state, buffer, &key, now);
        if apply_fragile_clipboard_paste_from_key(state, buffer, &key, now) {
            return Action::None;
        }
        let expected_paste = state.editor.collapsed_paste_text();
        apply_composer_inputs_with_scroll(
            state,
            renderer,
            buffer.observe_expected(key, now, expected_paste.as_deref()),
        )
    }
}

/// Empties the batch immediately, for the one case that cannot wait for it to go
/// idle: the character typed over a selection, which has to appear in the same
/// frame the selected text disappears from.
fn flush_composer_paste_now(state: &mut AppState, buffer: &mut ComposerPasteBuffer) -> bool {
    if let Some(text) = buffer.flush_now() {
        apply_composer_text(state, text);
        true
    } else {
        false
    }
}

fn apply_composer_preedit_input(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    input: PreeditInput,
) -> Action {
    let (text, host_enter) = match input {
        PreeditInput::Update(text) => (text, false),
        PreeditInput::EnterBoundary => (String::new(), true),
        PreeditInput::Swallowed => return Action::Tick(false),
        PreeditInput::Key(_) => return Action::None,
    };
    input_log::record(|| format!("preedit {text:?} host_enter={host_enter}"));
    // 한글 조합이 끝날 때 버퍼에 남은 음절과 구두점도 함께 확정한다.
    let flushed = flush_composer_paste_now(state, buffer);
    // DevezCode's mobile upload ends its image path with an empty frame. A busy
    // loop can split that path into typed-looking pieces, so look across them.
    let images = state.composer_image_count();
    if text.is_empty() && !state.has_pending_interaction() {
        let cursor = state.editor.display_cursor();
        attach_split_image_path(state, cursor.saturating_sub(1));
    }
    let flushed = flushed || state.composer_image_count() != images;
    state.host_enter_pending = host_enter;
    let preedit_changed = state.set_composer_preedit(&text);
    // 호스트의 전송 표식 바로 뒤에 Enter가 온다. 여기서 그리면 휴대폰이 비운
    // 입력창에 같은 질문이 다시 나타나므로 전송 결과를 그릴 때까지 기다린다.
    Action::Tick(!host_enter && (flushed || preedit_changed))
}

fn handle_host_enter(state: &mut AppState, renderer: &mut Renderer, key: KeyEvent) -> Option<Action> {
    state.take_host_enter(&key).then(|| {
        renderer.clear_selection();
        state.handle_key(key)
    })
}

fn flush_composer_paste(
    state: &mut AppState,
    buffer: &mut ComposerPasteBuffer,
    now: Instant,
) -> bool {
    if let Some(text) = buffer.flush_if_idle(now) {
        apply_composer_text(state, text);
        true
    } else {
        false
    }
}

fn local_attachment_path_from_paste(text: &str) -> Option<PathBuf> {
    // DevezCode는 끌어 놓거나 붙여 넣은 파일을 `@경로`로 보낸다.
    let text = text.trim();
    let text = text.strip_prefix('@').unwrap_or(text);
    let text = text.strip_prefix('"').and_then(|text| text.strip_suffix('"'))
        .or_else(|| text.strip_prefix('\'').and_then(|text| text.strip_suffix('\'')))
        .unwrap_or(text);
    let path = Path::new(text);
    if !is_local_attachment(path) {
        return None;
    }
    std::path::absolute(path).ok()
}

fn is_local_attachment(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    if crate::state::is_video_path(&path.to_string_lossy()) {
        return true;
    }
    let mut header = [0; 12];
    let Ok(bytes) = fs::File::open(path).and_then(|mut file| file.read(&mut header)) else {
        return false;
    };
    header[..bytes].starts_with(b"\x89PNG\r\n\x1a\n")
        || header[..bytes].starts_with(&[0xff, 0xd8, 0xff])
        || header[..bytes].starts_with(b"GIF87a")
        || header[..bytes].starts_with(b"GIF89a")
        || header[..bytes].starts_with(b"BM")
        || (bytes >= 12 && &header[..4] == b"RIFF" && &header[8..12] == b"WEBP")
}

fn write_clipboard_bmp(image: &ImageData<'_>) -> std::io::Result<PathBuf> {
    let directory = env::temp_dir().join("devez-vibe-images");
    fs::create_dir_all(&directory)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let path = directory.join(format!("clipboard-{stamp}.bmp"));
    let pixel_bytes = image.width.saturating_mul(image.height).saturating_mul(4);
    let file_size = 54usize.saturating_add(pixel_bytes).min(u32::MAX as usize) as u32;
    let mut bmp = Vec::with_capacity(file_size as usize);
    bmp.extend_from_slice(b"BM");
    bmp.extend_from_slice(&file_size.to_le_bytes());
    bmp.extend_from_slice(&[0; 4]);
    bmp.extend_from_slice(&54u32.to_le_bytes());
    bmp.extend_from_slice(&40u32.to_le_bytes());
    bmp.extend_from_slice(&(image.width as u32).to_le_bytes());
    bmp.extend_from_slice(&(image.height as u32).to_le_bytes());
    bmp.extend_from_slice(&1u16.to_le_bytes());
    bmp.extend_from_slice(&32u16.to_le_bytes());
    bmp.extend_from_slice(&[0; 24]);
    for row in (0..image.height).rev() {
        for rgba in image.bytes[row * image.width * 4..(row + 1) * image.width * 4].chunks_exact(4)
        {
            bmp.extend_from_slice(&[rgba[2], rgba[1], rgba[0], rgba[3]]);
        }
    }
    fs::write(&path, bmp)?;
    Ok(path)
}

fn sync_host_state(state: &AppState, renderer: &mut Renderer) {
    // Helpers may draw a BTW pane independently; it never owns the host tab.
    if state.side_parent_thread_id().is_some() {
        return;
    }
    renderer.report_rex_activity(state.rex_activity());
    if !state.host_loading() {
        let session = if state.thread_pending() {
            ""
        } else {
            state.host_session_id()
        };
        renderer.report_rex_resume(session, &state.cwd);
    }
    // Full frames and activity ticks share the same root state. Ticks also
    // retry a failed host write while rendering uses its animation-only path.
    // The turn flag and compaction are handed over separately: the host spins its
    // tab for both, but only a finished turn is a finished response.
    // Background children outlive the turn, so the tab stays busy until they end
    // and the runs their results start are over too.
    devezcode::sync(
        state.host_session_id(),
        state.host_busy(),
        state.compacting(),
        state.host_loading(),
        state.awaiting_input(),
    );
}

/// 상태 줄을 지금 화면을 보는 쪽(PC 또는 휴대폰)에 맞춘다.
fn sync_phone_view(state: &mut AppState, renderer: &Renderer) {
    state.set_phone_view(renderer.is_rex_ios() || devezcode::phone_view(renderer.terminal_size()));
}

fn draw(state: &mut AppState, renderer: &mut Renderer) -> Result<()> {
    let draw_started = Instant::now();
    sync_host_state(state, renderer);
    sync_phone_view(state, renderer);
    let discarded_prompt_ids = state.take_discarded_prompt_ids();
    renderer.remove_history_blocks(&discarded_prompt_ids)?;
    let committed = state.drain_committed();
    let view = state.view();
    devezcode::publish_chat(state, &committed, &discarded_prompt_ids, &view.live_blocks);
    let view_elapsed = draw_started.elapsed();
    let live_blocks = view.live_blocks.len();
    let live_bytes = view
        .live_blocks
        .iter()
        .map(|live| live.block.title.len() + live.block.body.len())
        .sum();
    let render_started = Instant::now();
    let result = renderer.render(&committed, view);
    if result.is_ok() {
        state.note_response_frame_rendered(&committed);
    }
    perf::record_draw(
        view_elapsed,
        render_started.elapsed(),
        live_blocks,
        live_bytes,
    );
    result
}

async fn wait_for_deadline(deadline: Option<Instant>) {
    match deadline {
        Some(deadline) => tokio::time::sleep_until(deadline.into()).await,
        None => std::future::pending().await,
    }
}

/// Moves `/login` into its waiting state from an `account/login/start` response.
/// The browser flow returns `authUrl`; the device flow returns a code to type.
fn start_login_flow(state: &mut AppState, method: LoginMethod, response: &Value) {
    let login_id = response.get("loginId").and_then(Value::as_str);
    match method {
        LoginMethod::Browser | LoginMethod::Claude => {
            let auth_url = response.get("authUrl").and_then(Value::as_str);
            match (login_id, auth_url) {
                (Some(login_id), Some(auth_url)) => {
                    state.begin_login(login_id.to_owned(), auth_url.to_owned());
                    if let Err(error) = open_url(auth_url) {
                        state.push_notice(
                            BlockKind::Warning,
                            "Browser open failed",
                            tr(
                                format!("{error}\n위 Sign-in URL을 직접 열어주세요."),
                                format!("{error}\nOpen the Sign-in URL above yourself."),
                            ),
                        );
                    }
                }
                _ => state.push_notice(
                    BlockKind::Error,
                    "Login failed",
                    tr(
                        "서버가 로그인 ID(loginId)나 로그인 URL(authUrl)을 보내지 않았습니다.\n/login으로 다시 시도하세요.",
                        "The server did not return a login ID (loginId) or login URL (authUrl).\nUse /login to try again.",
                    ),
                ),
            }
        }
        LoginMethod::DeviceCode => {
            let url = response.get("verificationUrl").and_then(Value::as_str);
            let user_code = response.get("userCode").and_then(Value::as_str);
            match (login_id, url, user_code) {
                (Some(login_id), Some(url), Some(user_code)) => state.begin_device_login(
                    login_id.to_owned(),
                    url.to_owned(),
                    user_code.to_owned(),
                ),
                _ => state.push_notice(
                    BlockKind::Error,
                    "Login failed",
                    tr(
                        "서버가 필요한 값(loginId, verificationUrl, userCode) 중 일부를 보내지 않았습니다.\n/login으로 다시 시도하세요.",
                        "The server did not return one or more required fields: loginId, verificationUrl, userCode.\nUse /login to try again.",
                    ),
                ),
            }
        }
    }
}

type AccountRead = (Option<String>, Option<AccountPlan>);
type ReadSlot<T> = Option<BoxFuture<'static, T>>;

#[derive(Default)]
pub(crate) struct BackgroundReads {
    account: ReadSlot<AccountRead>,
    sessions: ReadSlot<Result<backend::SessionPage>>,
    stall: ReadSlot<(String, Instant, bool)>,
    children: ReadSlot<(Instant, Vec<(String, Option<bool>)>)>,
    output: ReadSlot<(String, Instant, Option<Value>)>,
    watch: ReadSlot<Result<Value>>,
}

enum BackgroundRead {
    Account(AccountRead),
    Sessions(Result<backend::SessionPage>),
    Stall(String, Instant, bool),
    Children(Instant, Vec<(String, Option<bool>)>),
    Output(String, Instant, Option<Value>),
    Watch(Result<Value>),
}

// 완료될 때만 슬롯을 비운다. 키나 스트림이 먼저 도착하면 다음 회차에 같은 조회를 이어 간다.
async fn next_read<T>(slot: &mut ReadSlot<T>) -> T {
    let Some(future) = slot.as_mut() else { return std::future::pending().await };
    let result = future.await;
    *slot = None;
    result
}

impl BackgroundReads {
    async fn next(&mut self) -> BackgroundRead {
        tokio::select! {
            account = next_read(&mut self.account) => BackgroundRead::Account(account),
            result = next_read(&mut self.sessions) => BackgroundRead::Sessions(result),
            (id, at, running) = next_read(&mut self.stall) => BackgroundRead::Stall(id, at, running),
            (at, statuses) = next_read(&mut self.children) => BackgroundRead::Children(at, statuses),
            (id, at, output) = next_read(&mut self.output) => BackgroundRead::Output(id, at, output),
            result = next_read(&mut self.watch) => BackgroundRead::Watch(result),
        }
    }
}

fn start_plan_read(server: &BackendServer, state: &mut AppState) {
    if is_codex_model(state.selected_model_name()) && let Some(client) = server.client() {
        state.reads.account = Some(async move {
            (None, client.request("account/rateLimits/read", json!({})).await.ok()
                .map(|response| AccountPlan::from_rate_limits(&response)))
        }.boxed());
    }
}

fn start_background_reads(server: &BackendServer, state: &mut AppState, main: bool) {
    if !state.session_list_pending() { state.reads.sessions = None; }
    if state.take_account_refresh() {
        state.reads.account = Some(read_account(server, state).boxed());
    }
    if main && state.reads.children.is_none() {
        let ids = state.take_codex_subagent_probes();
        if !ids.is_empty() {
            let client = server.client();
            let at = Instant::now();
            state.reads.children = Some(async move { (at, codex_subagent_statuses(client, ids).await) }.boxed());
        }
    }
    if main && state.reads.stall.is_none() && let Some(id) = state.take_stall_probe() {
        let request = server.turn_status(&state.thread_id, id.clone());
        let at = Instant::now();
        state.reads.stall = Some(async move {
            let running = match timeout(Duration::from_secs(5), request).await {
                Ok(Ok(status)) => status["sessionMissing"] != true
                    && (status["known"] != true || status["running"] != false),
                _ => true,
            };
            (id, at, running)
        }.boxed());
    }
    if main && state.reads.watch.is_none() && let Some(id) = state.take_subagent_watch_change() {
        state.reads.watch = Some(server.task_request(&state.thread_id, "subagent/watch", id).boxed());
    }
    if state.reads.output.is_none() && let Some(id) = state.take_task_output_request() {
        let request = server.task_request(&state.thread_id, "task/output", Some(id.clone()));
        let at = Instant::now();
        state.reads.output = Some(async move {
            (id, at, timeout(Duration::from_secs(2), request).await.ok().and_then(Result::ok))
        }.boxed());
    }
}

/// 브리지는 CLI가 UTF-8로 잘못 푼 출력이면 원본 바이트를 `rawOutput`에 함께 보낸다.
fn task_output_text(response: &Value) -> Option<String> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};

    let raw = response.get("rawOutput").and_then(Value::as_str).and_then(|raw| STANDARD.decode(raw).ok());
    match raw {
        Some(raw) => Some(output_text::command_output(&raw).into_owned()),
        None => response.get("output").and_then(Value::as_str).map(str::to_owned),
    }
}

fn apply_background_read(server: &BackendServer, state: &mut AppState, update: BackgroundRead) -> Action {
    match update {
        BackgroundRead::Account(account) => apply_account(state, account),
        BackgroundRead::Sessions(result) => return finish_session_list(server, state, result),
        BackgroundRead::Stall(id, at, running) => {
            if running || !state.stall_probe_current(at) || !state.resolve_stall_probe(&id) {
                return Action::Tick(false);
            }
            return state.take_queued_prompt().map(|queued| state.start_queued_prompt(queued))
                .unwrap_or(Action::None);
        }
        BackgroundRead::Children(at, statuses) => {
            if !state.subagent_probe_current(at) { return Action::Tick(false); }
            let mut changed = false;
            for (id, running) in statuses {
                changed |= state.resolve_codex_subagent_probe(&id, running);
            }
            return Action::Tick(changed);
        }
        BackgroundRead::Output(id, at, output) => {
            if !state.task_output_current(&id, at) { return Action::Tick(false); }
            match output {
                Some(response) => match task_output_text(&response) {
                    Some(output) => state.set_task_output(&id, output),
                    None => return Action::Tick(state.task_output_missing(&id)),
                },
                None => return Action::Tick(state.task_output_failed(&id)),
            }
        }
        BackgroundRead::Watch(Err(error)) => state.push_notice(BlockKind::Error, "Subagent view failed", error.to_string()),
        BackgroundRead::Watch(Ok(_)) => return Action::Tick(false),
    }
    Action::None
}

async fn codex_subagent_statuses(
    client: Option<app_server::AppServerClient>,
    ids: Vec<String>,
) -> Vec<(String, Option<bool>)> {
    const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

    let Some(client) = client else {
        return ids.into_iter().map(|id| (id, None)).collect();
    };
    futures_util::future::join_all(ids.into_iter().map(|id| {
        let client = client.clone();
        async move {
            let params = json!({ "threadId": id.clone() });
            let running = match timeout(PROBE_TIMEOUT, client.request("thread/read", params)).await
            {
                Ok(Ok(response)) => codex_thread_running(&response),
                _ => None,
            };
            (id, running)
        }
    }))
    .await
}

fn codex_thread_running(response: &Value) -> Option<bool> {
    match response
        .pointer("/thread/status/type")
        .and_then(Value::as_str)
    {
        Some("active") => Some(true),
        Some("idle" | "notLoaded" | "systemError") => Some(false),
        _ => None,
    }
}

async fn refresh_account(server: &BackendServer, state: &mut AppState) {
    let account = read_account(server, state).await;
    apply_account(state, account);
}

/// The account label and plan, read from a shared borrow so `/status` can keep
/// painting while the runtime answers. `None` leaves the current value.
fn read_account(server: &BackendServer, state: &AppState) -> impl Future<Output = AccountRead> + Send + use<> {
    let client = server.integration_client(state.selected_model_name());
    let cwd = state.cwd.clone();
    let acp = open_code::AcpAgent::of_model(state.selected_model_name());
    async move {
        match client {
            Some(IntegrationClient::Claude(client)) => {
                let account = client.request("account/read", json!({"cwd": cwd})).await;
                (account.ok().as_ref().and_then(claude_account_label), None)
            }
            Some(IntegrationClient::Codex(client)) => {
                let (account, plan) = tokio::join!(
                    client.request("account/read", json!({"refreshToken": false})),
                    client.request("account/rateLimits/read", json!({})),
                );
                (account.ok().as_ref().map(codex_account_label), plan.ok().as_ref().map(AccountPlan::from_rate_limits))
            }
            None => match acp {
                Some(agent) => (Some(format!("{} CLI", agent.label())), Some(AccountPlan::default())),
                None => (None, None),
            },
        }
    }
}

fn apply_account(state: &mut AppState, (label, plan): (Option<String>, Option<AccountPlan>)) {
    if let Some(label) = label {
        state.set_account(label);
    }
    if let Some(plan) = plan {
        state.set_account_plan(plan);
    }
}

fn claude_account_label(account: &Value) -> Option<String> {
    if account.get("loggedIn").and_then(Value::as_bool) == Some(false) {
        return Some("signed out".to_owned());
    }
    account
        .get("email")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .or_else(|| {
            account
                .get("authMethod")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(|value| format!("Claude {value}"))
        })
}

/// Claude only reports usage when a turn ends, so a resumed session would show an
/// empty context on the status line. The bridge replays the stored totals instead.
/// Codex's `thread/resume` carries no `tokenUsage`, so its context reading and
/// window fall back to the last `token_count` the rollout recorded.
fn apply_resumed_token_usage(
    state: &mut AppState,
    response: &Value,
    rollout: Option<&rollout::Rollout>,
) {
    let Some(usage) = response
        .get("tokenUsage")
        .filter(|value| !value.is_null())
        .cloned()
        .or_else(|| rollout.and_then(|rollout| rollout.token_usage.clone()))
    else {
        return;
    };
    let params = json!({ "threadId": state.thread_id, "tokenUsage": usage });
    state.handle_notification("thread/tokenUsage/updated", &params);
}

fn apply_claude_account_metadata(state: &mut AppState, response: &Value) {
    if !response
        .get("model")
        .and_then(Value::as_str)
        .is_some_and(claude::is_claude_model)
    {
        return;
    }
    let account = response.get("account").filter(|value| !value.is_null());
    let usage = response.get("usage").filter(|value| !value.is_null());
    let label = account
        .and_then(|account| account.get("email"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("Claude subscription");
    state.set_account(label.to_owned());
    state.set_account_plan(AccountPlan::from_claude(account, usage));
}

/// The Codex account label, or `None` when Codex needs a sign-in — never signed
/// in, or a login that expired and could not be refreshed.
async fn resume_models(server: &BackendServer) -> Result<Value> {
    server.request("model/list", json!({ "includeHidden": false, "limit": 100 })).await
}

async fn startup_account(server: &BackendServer) -> Result<Option<String>> {
    // 일시적인 워크스페이스 연결 실패는 한 번만 다시 확인한다.
    match ensure_account(server).await {
        Err(_) => {
            tokio::time::sleep(Duration::from_secs(1)).await;
            ensure_account(server).await
        }
        done => done,
    }
}

async fn ensure_account(server: &BackendServer) -> Result<Option<String>> {
    let response = server
        .request("account/read", json!({ "refreshToken": false }))
        .await?;
    Ok((!codex_needs_sign_in(&response)).then(|| codex_account_label(&response)))
}

/// Startup notice for an `account/read` that failed twice: which step broke, the
/// likely cause, what to try, and the condensed provider message.
fn codex_account_error_notice(error: &str) -> String {
    let lower = error.to_ascii_lowercase();
    let cause = if lower.contains("workspace routing") {
        tr(
            "ChatGPT 워크스페이스 정보를 받아 오는 데 시간이 초과되었습니다.",
            "Timed out fetching the ChatGPT workspace info.",
        )
    } else if lower.contains("timed out") || lower.contains("timeout") {
        tr("Codex 계정 서버의 응답 시간이 초과되었습니다.", "The Codex account server timed out.")
    } else {
        tr("Codex가 계정 정보를 반환하지 못했습니다.", "Codex couldn't return the account info.")
    };
    let action = tr(
        "대개 일시적입니다. 잠시 후 dvz를 다시 실행하고, 반복되면 네트워크·VPN을 확인하거나 /login으로 다시 로그인하세요.",
        "This is usually temporary. Restart dvz shortly; if it repeats, check the network or VPN, or sign in again with /login.",
    );
    let original = app_server::condense_error_message(error);
    tr(
        format!("{cause}\n{action}\n원문: {original}"),
        format!("{cause}\n{action}\nDetail: {original}"),
    )
}

fn codex_needs_sign_in(response: &Value) -> bool {
    response.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true)
        && response.get("account").is_none_or(Value::is_null)
}

fn codex_account_label(response: &Value) -> String {
    let account = response.get("account").unwrap_or(&Value::Null);
    if account.is_null() && response.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(true) {
        return "signed out".to_owned();
    }
    match account.get("type").and_then(Value::as_str) {
        // The plan gets its own welcome row, so only the signed-in id is added
        // here. An email already says this is the OAuth sign-in rather than a key
        // or a Bedrock role, so it stands alone — every session here runs against
        // Codex, which makes naming the provider a word that never varies.
        Some("chatgpt") => match account.get("email").and_then(Value::as_str) {
            Some(email) if !email.is_empty() => email.to_owned(),
            // With no address to show, the sign-in method is all that is left.
            _ => "ChatGPT".to_owned(),
        },
        Some("apiKey") => "OpenAI API key".to_owned(),
        Some("amazonBedrock") => "Amazon Bedrock".to_owned(),
        Some(other) => other.to_owned(),
        None => "Local provider".to_owned(),
    }
}

fn launch_resume_params(
    thread_id: &str,
    model: Option<&str>,
    resume_cwd: Option<&Path>,
    claude: &ClaudeSessionSettings,
    effort: Option<&str>,
) -> Value {
    let mut params = resume_thread_params(thread_id, claude);
    if let Some(model) = model {
        params["model"] = json!(model);
    }
    // Codex는 config만 보내면 기록한 모델을 잃는다. 둘 다 지정한 경우에만 같이 보낸다.
    if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
        params["effort"] = json!(effort);
        if model.is_some() {
            params["config"] = json!({ "model_reasoning_effort": effort });
        }
    }
    if let Some(cwd) = resume_cwd {
        params["cwd"] = json!(cwd.to_string_lossy());
    }
    params
}

const ACTIVE_WRITER_RESUME_ERROR: &str = "already has an active writer";

async fn request_resume_thread(server: &BackendServer, params: Value) -> Result<LoadedSession> {
    let mut response = server.request("thread/resume", params).await
        .map_err(|error| anyhow::anyhow!(resume_error_message(&error.to_string())))?;
    let thread = thread_with_initial_turns(&mut response)?;
    let id = thread["id"].as_str().context(tr("재개한 thread에 id가 없습니다.", "The resumed thread has no id."))?.to_owned();
    // 기록 전체를 기다리는 동안에도 재개 화면의 입력과 취소가 계속 동작해야 한다.
    let (history, rollout) = tokio::join!(
        hydrate_thread_history(server, thread),
        load_resumed_rollout(server, &id),
    );
    response["thread"] = history?;
    Ok(LoadedSession { response, rollout })
}

fn resume_error_message(error: &str) -> String {
    if error.contains(ACTIVE_WRITER_RESUME_ERROR) {
        tr(
            "이 대화는 다른 Codex 창에서 사용 중입니다. 기존 대화를 닫은 뒤 다시 시도하세요.",
            "Another Codex window is using this conversation. Close it there, then try again.",
        )
        .to_owned()
    } else {
        error.to_owned()
    }
}

fn session_list_params(
    cwd: Option<&Path>,
    search: Option<&str>,
    limit: u64,
    provider_model: Option<&str>,
) -> Value {
    let mut params = json!({
        "limit": limit,
        "sortKey": "updated_at",
        "sortDirection": "desc"
    });
    if let Some(cwd) = cwd {
        params["cwd"] = json!(cwd.to_string_lossy());
    }
    if let Some(search) = search {
        params["searchTerm"] = json!(search);
    }
    if let Some(model) = provider_model {
        params["provider"] = json!(session_provider(model));
    }
    params
}

async fn list_sessions(
    server: &BackendServer,
    cwd: Option<&Path>,
    search: Option<&str>,
    limit: u64,
    provider_model: Option<&str>,
) -> Result<Vec<SessionInfo>> {
    let params = session_list_params(cwd, search, limit, provider_model);
    Ok(parse_session_list(server.request("thread/list", params).await?))
}

fn parse_session_list(response: Value) -> Vec<SessionInfo> {
    response
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(SessionInfo::from_value)
        .collect()
}

async fn resolve_session_target(
    server: &BackendServer,
    target: &str,
    cwd: Option<&Path>,
    provider_model: Option<&str>,
) -> Result<String> {
    if looks_like_thread_id(target) {
        return Ok(target.to_owned());
    }

    let sessions = list_sessions(server, cwd, Some(target), 100, provider_model).await?;
    let exact = sessions.iter().find(|session| {
        session
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(target))
            && cwd.is_none_or(|cwd| path_matches(&session.cwd, cwd))
    });
    let fallback = sessions.iter().find(|session| {
        session
            .name
            .as_deref()
            .is_some_and(|name| name.eq_ignore_ascii_case(target))
    });
    exact
        .or(fallback)
        .or_else(|| (sessions.len() == 1).then(|| &sessions[0]))
        .map(|session| session.id.clone())
        .with_context(|| tr(format!("`{target}` 세션을 찾을 수 없습니다."), format!("Can't find session `{target}`.")))
}

fn looks_like_thread_id(value: &str) -> bool {
    value.starts_with("ses_")
        || (value.len() >= 32 && value.chars().filter(|ch| *ch == '-').count() >= 4)
}

fn path_matches(value: &str, path: &Path) -> bool {
    let path = path.to_string_lossy();
    #[cfg(windows)]
    {
        value.eq_ignore_ascii_case(&path)
    }
    #[cfg(not(windows))]
    {
        value == path
    }
}

fn parse_models(response: &Value) -> Vec<ModelInfo> {
    let mut models = response
        .get("data")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(ModelInfo::from_value)
        .collect::<Vec<_>>();
    load_model_context_windows(&mut models);
    models
}

fn choose_model<'a>(models: &'a [ModelInfo], requested: Option<&str>) -> Result<&'a ModelInfo> {
    if let Some(requested) = requested {
        return models
            .iter()
            .find(|model| model.matches_query(requested))
            .with_context(|| {
                tr(
                    format!("모델 카탈로그에 `{requested}`가 없습니다."),
                    format!("`{requested}` isn't in the model catalog."),
                )
            });
    }
    models
        .iter()
        .find(|model| model.is_default)
        .or_else(|| models.first())
        .context(tr("기본 모델을 찾을 수 없습니다.", "Can't find the default model."))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StartupModelSelection {
    model: String,
    effort: String,
}

/// The first frame is drawn before `thread/start` answers, so it must use the
/// same root-level Codex defaults the server will use for a new thread.
fn resolve_startup_model(
    models: &[ModelInfo],
    cli_model: Option<&str>,
    cli_effort: Option<&str>,
    config: &str,
) -> Result<StartupModelSelection> {
    let configured_model = root_config_value(config, "model");
    let model = match cli_model {
        Some(requested) => choose_model(models, Some(requested))?,
        None => configured_model
            .and_then(|requested| models.iter().find(|model| model.matches_query(requested)))
            .unwrap_or(choose_model(models, None)?),
    };

    let effort = match cli_effort {
        Some(effort) => {
            validate_effort(models, &model.model, Some(effort))?;
            effort.to_owned()
        }
        None => root_config_value(config, "model_reasoning_effort")
            .filter(|effort| model.supports_effort(effort))
            .unwrap_or(&model.default_effort)
            .to_owned(),
    };

    Ok(StartupModelSelection {
        model: model.model.clone(),
        effort,
    })
}

fn should_fallback_to_claude(codex_available: bool, requested_model: Option<&str>) -> bool {
    !codex_available && requested_model.is_some_and(is_codex_model)
}

fn requested_startup_model<'a>(
    cli_model: Option<&'a str>,
    provider_config: &'a str,
) -> Option<&'a str> {
    cli_model.or_else(|| root_config_value(provider_config, "model"))
}

fn is_codex_model(model: &str) -> bool {
    !claude::is_claude_model(model) && open_code::AcpAgent::of_model(model).is_none()
}

fn session_provider(model: &str) -> &'static str {
    if claude::is_claude_model(model) {
        "claude"
    } else if let Some(agent) = open_code::AcpAgent::of_model(model) {
        agent.backend()
    } else {
        "codex"
    }
}

fn preferred_claude_model(models: &[ModelInfo]) -> Option<&str> {
    models
        .iter()
        .filter(|model| claude::is_claude_model(&model.model))
        .find(|model| model.is_default)
        .or_else(|| {
            models
                .iter()
                .find(|model| claude::is_claude_model(&model.model))
        })
        .map(|model| model.model.as_str())
}

fn read_startup_config() -> String {
    let provider = backend::read_provider_config();
    let codex = state::codex_home()
        .and_then(|home| fs::read_to_string(home.join("config.toml")).ok())
        .unwrap_or_default();
    format!("{provider}\n{codex}")
}

fn root_config_value<'a>(config: &'a str, name: &str) -> Option<&'a str> {
    config
        .lines()
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter_map(|line| line.split('#').next())
        .filter_map(|line| line.split_once('='))
        .find_map(|(key, value)| {
            (key.trim() == name).then(|| value.trim().trim_matches(['"', '\'']))
        })
        .filter(|value| !value.is_empty())
}

fn validate_effort(models: &[ModelInfo], model_name: &str, effort: Option<&str>) -> Result<()> {
    let Some(effort) = effort.filter(|effort| !effort.is_empty()) else {
        return Ok(());
    };
    let Some(model) = models
        .iter()
        .find(|model| model.id == model_name || model.model == model_name)
    else {
        return Ok(());
    };
    if !model.supports_effort(effort) {
        let supported = model
            .efforts
            .iter()
            .map(|effort| effort.id.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let supported = if supported.is_empty() {
            tr("없음", "none")
        } else {
            &supported
        };
        let model = &model.display_name;
        bail!(tr(
            format!("`{model}` 모델은 `{effort}` reasoning을 지원하지 않습니다. 지원값: {supported}"),
            format!("Model `{model}` doesn't support `{effort}` reasoning. Supported: {supported}"),
        ));
    }
    Ok(())
}

fn resolve_cwd(requested: Option<&Path>) -> Result<PathBuf> {
    let path = requested
        .map(Path::to_path_buf)
        .unwrap_or(
            env::current_dir()
                .context(tr("현재 작업 폴더를 확인할 수 없습니다.", "Can't determine the current working folder."))?,
        );
    let resolved = path
        .canonicalize()
        .with_context(|| {
            let path = path.display();
            tr(format!("작업 폴더를 열 수 없습니다: {path}"), format!("Can't open the working folder: {path}"))
        })?;
    Ok(plain_windows_path(resolved))
}

/// Longest path that still works without the verbatim prefix on a machine that
/// never enabled long paths.
const MAX_PLAIN_PATH: usize = 255;

/// `canonicalize` hands back a Windows verbatim path (`\\?\C:\Source\DevezCode`),
/// and that prefix follows the folder everywhere: the welcome card, and every `cwd`
/// the runtimes echo back. Only paths short enough to survive without it lose it.
fn plain_windows_path(path: PathBuf) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path;
    };
    let plain = match text.strip_prefix(r"\\?\UNC\") {
        // `\\?\UNC\server\share` is `\\server\share` once the prefix comes off.
        Some(share) => format!(r"\\{share}"),
        None => match text.strip_prefix(r"\\?\") {
            Some(rest) => rest.to_owned(),
            None => return path,
        },
    };
    if plain.len() > MAX_PLAIN_PATH {
        return path;
    }
    PathBuf::from(plain)
}

#[cfg(test)]
mod tests {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    use state::EffortInfo;
    use theme::ThemeKind;

    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn local_shell_command_runs_without_a_provider() {
        let output = local_shell_command("Write-Output '직접 실행'", ".")
            .output()
            .await
            .expect("PowerShell starts");

        assert!(output.status.success());
        assert_eq!(local_shell_output(&output.stdout, &output.stderr), "직접 실행");
    }

    #[test]
    fn task_output_prefers_the_raw_bytes_over_the_broken_text() {
        let text = |response: Value| task_output_text(&response);
        assert_eq!(text(json!({"output": "ready"})).as_deref(), Some("ready"));
        // "완료\n"의 UTF-8 바이트.
        assert_eq!(text(json!({"output": "\u{fffd}", "rawOutput": "7JmE66OMCg=="})).as_deref(), Some("완료\n"));
        assert_eq!(text(json!({"output": "kept", "rawOutput": "not base64!"})).as_deref(), Some("kept"));
        assert_eq!(text(json!({})), None);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn stopping_a_local_shell_ends_it_with_its_output() {
        let mut process = local_shell_command("Write-Output started; Start-Sleep -Seconds 60", ".");
        process
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = process.spawn().expect("PowerShell starts");
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let run = tokio::spawn(run_shell_child(child, stopped));
        tokio::time::sleep(Duration::from_secs(3)).await;
        stop.send(()).unwrap();

        let (stdout, stderr, code) = tokio::time::timeout(Duration::from_secs(10), run)
            .await
            .expect("stop ends the shell within seconds")
            .unwrap()
            .unwrap();
        assert_eq!(code, None);
        assert_eq!(local_shell_output(&stdout, &stderr), "started");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_shell_that_leaves_a_child_holding_the_pipe_keeps_its_output() {
        let mut process = local_shell_command(
            "Write-Output hi; Start-Process -NoNewWindow ping -ArgumentList '-n','20','127.0.0.1'",
            ".",
        );
        process
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let child = process.spawn().expect("PowerShell starts");
        let (_stop, stopped) = tokio::sync::oneshot::channel();
        let started = Instant::now();
        let (stdout, stderr, code) = tokio::time::timeout(
            Duration::from_secs(15),
            run_shell_child(child, stopped),
        )
        .await
        .expect("the shell ends without waiting for its child")
        .unwrap();
        assert_eq!(code, Some(0));
        assert!(local_shell_output(&stdout, &stderr).contains("hi"));
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn claude_account_status_prefers_email_and_reports_signed_out() {
        assert_eq!(
            claude_account_label(&json!({
                "loggedIn": true,
                "authMethod": "claude.ai",
                "email": "claude@example.com"
            }))
            .as_deref(),
            Some("claude@example.com")
        );
        assert_eq!(
            claude_account_label(&json!({ "loggedIn": false })).as_deref(),
            Some("signed out")
        );
    }

    #[test]
    fn codex_child_thread_status_distinguishes_running_terminal_and_unknown() {
        assert_eq!(
            codex_thread_running(&json!({ "thread": { "status": { "type": "active" } } })),
            Some(true)
        );
        for terminal in ["idle", "notLoaded", "systemError"] {
            assert_eq!(
                codex_thread_running(&json!({ "thread": { "status": { "type": terminal } } })),
                Some(false)
            );
        }
        assert_eq!(codex_thread_running(&json!({ "thread": {} })), None);
    }

    /// Drives a key through the same path the event loop uses. The renderer is
    /// the real one so scroll and vertical-move keys resolve as they do in the
    /// app instead of against a second, drifting copy of the branch.
    fn observe_key(
        state: &mut AppState,
        buffer: &mut ComposerPasteBuffer,
        key: KeyEvent,
        now: Instant,
    ) -> Action {
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        observe_composer_key_with_scroll(state, &mut renderer, buffer, key, now)
    }

    #[test]
    fn the_resolved_folder_drops_the_windows_verbatim_prefix() {
        assert_eq!(
            plain_windows_path(PathBuf::from(r"\\?\C:\Source\DevezCode")),
            PathBuf::from(r"C:\Source\DevezCode")
        );
        assert_eq!(
            plain_windows_path(PathBuf::from(r"\\?\UNC\server\share\work")),
            PathBuf::from(r"\\server\share\work")
        );
        // Plain paths pass through, and a path that needs the prefix keeps it.
        assert_eq!(
            plain_windows_path(PathBuf::from(r"C:\Source\DevezCode")),
            PathBuf::from(r"C:\Source\DevezCode")
        );
        let long = format!(r"\\?\C:\{}", "segment\\".repeat(40));
        assert_eq!(
            plain_windows_path(PathBuf::from(&long)),
            PathBuf::from(long)
        );
    }

    #[test]
    fn probe_second_syllable_preedit_survives_the_commit_before_it() {
        use crossterm::event::{KeyEventKind, KeyEventState};
        use preedit::{PREEDIT_END, PREEDIT_START, PreeditCapture, PreeditInput};
        fn release(ch: char) -> KeyEvent {
            KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Release,
                state: KeyEventState::NONE,
            }
        }
        fn frame(text: char) -> Vec<KeyEvent> {
            vec![
                release(PREEDIT_START),
                press(KeyCode::Char(text), KeyModifiers::NONE),
                release(text),
                release(PREEDIT_END),
            ]
        }
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();
        let mut capture = PreeditCapture::default();
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let t0 = Instant::now();
        let mut keys = Vec::new();
        keys.extend(frame('ㅇ'));
        keys.extend(frame('아'));
        keys.extend(frame('안'));
        keys.push(press(KeyCode::Char('안'), KeyModifiers::NONE));
        keys.push(release('안'));
        keys.extend(frame('ㄴ'));
        let mut log = Vec::new();
        for (index, key) in keys.into_iter().enumerate() {
            let now = t0 + Duration::from_micros(200 * index as u64);
            if capture.claims(&key) {
                if let PreeditInput::Update(text) = capture.observe(key) {
                    flush_composer_paste_now(&mut state, &mut buffer);
                    let changed = state.set_composer_preedit(&text);
                    log.push(format!(
                        "preedit {text:?} changed={changed} text={:?}",
                        state.editor.text()
                    ));
                }
            } else {
                let action =
                    observe_composer_key_with_scroll(&mut state, &mut renderer, &mut buffer, key, now);
                log.push(format!(
                    "key {:?} {:?} tick_false={} buffering={}",
                    key.code,
                    key.kind,
                    matches!(action, Action::Tick(false)),
                    buffer.is_buffering()
                ));
            }
        }
        println!("{}", log.join("\n"));
        assert_eq!(state.editor.text(), "안");
        assert_eq!(state.view().composer_preedit, "ㄴ");
        assert!(!buffer.is_buffering());
    }

    #[test]
    fn preedit_end_repaints_a_flushed_space_or_punctuation() {
        for trailing in [' ', '('] {
            let mut state = starting_state();
            let mut buffer = ComposerPasteBuffer::new();
            let t0 = Instant::now();
            state.set_composer_preedit("가");

            assert!(
                buffer
                    .observe(press(KeyCode::Char('가'), KeyModifiers::NONE), t0)
                    .is_empty()
            );
            assert!(
                buffer
                    .observe(
                        press(KeyCode::Char(trailing), KeyModifiers::NONE),
                        t0 + Duration::from_millis(1),
                    )
                    .is_empty()
            );

            let action = apply_composer_preedit_input(
                &mut state,
                &mut buffer,
                PreeditInput::Update(String::new()),
            );

            assert!(matches!(action, Action::Tick(true)));
            assert_eq!(state.editor.text(), format!("가{trailing}"));
            assert_eq!(state.view().composer_preedit, "");
            assert!(!buffer.is_buffering());
        }
    }

    #[test]
    fn a_committed_syllable_is_not_doubled_by_its_preedit_in_a_question() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({ "questions": [{ "id": "q1", "question": "어느 것인가요?" }] }),
        );
        let mut buffer = ComposerPasteBuffer::new();
        let t0 = Instant::now();
        state.set_composer_preedit("가");
        observe_key(&mut state, &mut buffer, press(KeyCode::Char('가'), KeyModifiers::NONE), t0);

        // The buffer goes idle before the host's next frame arrives.
        assert!(flush_composer_paste(&mut state, &mut buffer, t0 + Duration::from_millis(50)));

        let overlay = state.view().overlay.expect("question");
        assert_eq!(overlay.input.map(Editor::text).as_deref(), Some("가"));
        assert_eq!(state.composer_preedit(), "");
    }

    #[cfg(windows)]
    #[test]
    fn host_empty_frame_attaches_an_image_path_that_arrived_as_typing() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();
        // 앞 글은 띄어쓰기 없이 경로와 붙어 올 수 있다.
        let paths = ["note ", "이거 봐줘", "abc"].into_iter().enumerate().map(|(index, note)| {
            let path = std::env::temp_dir().join(format!(
                "devez-mobile-frame-image-{}-{index}.png",
                std::process::id()
            ));
            std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
            // A busy loop let the path arrive slowly, so it reached the editor as typing.
            state.handle_buffered_composer_text(note, false);
            state.handle_buffered_composer_text(&path.to_string_lossy(), false);
            assert_eq!(state.composer_image_count(), index);

            let action = apply_composer_preedit_input(&mut state, &mut buffer, PreeditInput::Update(String::new()));

            assert!(matches!(action, Action::Tick(true)));
            assert_eq!(state.composer_image_count(), index + 1);
            path
        }).collect::<Vec<_>>();
        assert_eq!(state.editor.text(), "note 이거 봐줘abc");
        // 바로 뒤에서 지우기 한 번이면 사진만 사라지고 앞 글은 남는다.
        state.handle_key(press(KeyCode::Backspace, KeyModifiers::NONE));
        assert_eq!((state.editor.text().as_str(), state.composer_image_count()), ("note 이거 봐줘abc", 2));
        for path in paths {
            std::fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn host_enter_flushes_text_without_painting_it_back_into_the_composer() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::default();
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let now = Instant::now();
        for ch in "질문".chars() {
            assert!(
                buffer
                    .observe(press(KeyCode::Char(ch), KeyModifiers::NONE), now)
                    .is_empty()
            );
        }
        state.set_composer_preedit("문");
        let action =
            apply_composer_preedit_input(&mut state, &mut buffer, PreeditInput::EnterBoundary);
        assert!(matches!(action, Action::Tick(false)));
        assert_eq!(state.editor.text(), "질문");
        assert_eq!(state.composer_preedit(), "");
        assert!(!buffer.is_buffering());
        assert!(matches!(
            apply_composer_preedit_input(&mut state, &mut buffer, PreeditInput::Swallowed),
            Action::Tick(false)
        ));
        let enter = press(KeyCode::Enter, KeyModifiers::NONE);
        assert!(matches!(
            handle_host_enter(&mut state, &mut renderer, enter),
            Some(Action::Submit(text)) if text == "질문"
        ));
        assert!(state.editor.is_empty());
        assert!(handle_host_enter(&mut state, &mut renderer, enter).is_none());
    }

    #[test]
    fn host_enter_submits_a_collapsed_paste_that_starts_with_a_newline() {
        let text = "\none\ntwo\nthree\nfour\nfive";
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::default();
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let now = Instant::now();
        assert!(apply_clipboard_text_paste(&mut state, &mut buffer, text, now));
        assert_eq!(state.editor.paste_summary_lines(), Some(6));

        apply_composer_preedit_input(&mut state, &mut buffer, PreeditInput::EnterBoundary);
        let enter = press(KeyCode::Enter, KeyModifiers::NONE);
        let release = KeyEvent {
            kind: KeyEventKind::Release,
            ..enter
        };
        assert!(handle_host_enter(&mut state, &mut renderer, release).is_none());

        assert!(matches!(
            handle_host_enter(&mut state, &mut renderer, enter),
            Some(Action::Submit(prompt)) if prompt == text
        ));
        assert!(state.editor.is_empty());
        assert!(handle_host_enter(&mut state, &mut renderer, enter).is_none());
    }

    #[test]
    fn an_ime_end_and_a_modified_enter_keep_their_existing_input_paths() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::default();
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let enter = press(KeyCode::Enter, KeyModifiers::NONE);
        apply_composer_preedit_input(
            &mut state,
            &mut buffer,
            PreeditInput::Update(String::new()),
        );
        assert!(handle_host_enter(&mut state, &mut renderer, enter).is_none());

        state.handle_paste("first line");
        apply_composer_preedit_input(&mut state, &mut buffer, PreeditInput::EnterBoundary);
        let shift_enter = press(KeyCode::Enter, KeyModifiers::SHIFT);
        assert!(handle_host_enter(&mut state, &mut renderer, shift_enter).is_none());
        observe_composer_key_with_scroll(
            &mut state,
            &mut renderer,
            &mut buffer,
            shift_enter,
            Instant::now(),
        );
        assert_eq!(state.editor.text(), "first line\n");
        assert!(handle_host_enter(&mut state, &mut renderer, enter).is_none());
    }

    fn starting_state() -> AppState {
        AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            Vec::new(),
            "gpt-5.6-sol",
            None,
        )
    }

    fn press(code: KeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    /// While a sent prompt waits for its session, typing, pasting and scrolling
    /// go through, the keys and clicks that act on the prompt wait, and once
    /// waiting starts only the release of a key already typed is dropped.
    #[test]
    fn a_sent_prompt_holds_its_own_keys_and_lets_typing_through() {
        use crossterm::event::KeyEventState;
        fn key(code: KeyCode, modifiers: KeyModifiers) -> input_hub::Incoming {
            Ok(Event::Key(press(code, modifiers)))
        }
        fn release(ch: char) -> input_hub::Incoming {
            Ok(Event::Key(KeyEvent {
                code: KeyCode::Char(ch),
                modifiers: KeyModifiers::NONE,
                kind: KeyEventKind::Release,
                state: KeyEventState::NONE,
            }))
        }
        fn mouse(kind: MouseEventKind) -> input_hub::Incoming {
            Ok(Event::Mouse(MouseEvent {
                kind,
                column: 0,
                row: 0,
                modifiers: KeyModifiers::NONE,
            }))
        }

        for live in [
            key(KeyCode::Char('a'), KeyModifiers::NONE),
            key(KeyCode::Char('가'), KeyModifiers::SHIFT),
            key(KeyCode::Backspace, KeyModifiers::NONE),
            key(KeyCode::Up, KeyModifiers::NONE),
            key(KeyCode::Char('v'), KeyModifiers::CONTROL),
            key(KeyCode::Backspace, KeyModifiers::CONTROL),
            key(KeyCode::Left, KeyModifiers::CONTROL),
            release('★'),
            mouse(MouseEventKind::ScrollUp),
            Ok(Event::Paste("붙여넣기".to_owned())),
        ] {
            assert!(!waits_for_session(&live, false), "{live:?}");
        }
        for waiting in [
            key(KeyCode::Esc, KeyModifiers::NONE),
            key(KeyCode::BackTab, KeyModifiers::SHIFT),
            key(KeyCode::Up, KeyModifiers::SHIFT),
            key(KeyCode::Right, KeyModifiers::SHIFT),
            // Alt+V also switches the vibe preset, which needs the session to save.
            key(KeyCode::Char('v'), KeyModifiers::ALT),
            key(KeyCode::Char('a'), KeyModifiers::CONTROL),
            key(KeyCode::Char('c'), KeyModifiers::CONTROL),
            mouse(MouseEventKind::Down(MouseButton::Left)),
        ] {
            assert!(waits_for_session(&waiting, false), "{waiting:?}");
        }
        assert!(waits_for_session(
            &key(KeyCode::Char('a'), KeyModifiers::NONE),
            true
        ));

        // A typed Enter passes on as a key; one inside a paste run is a line.
        let now = Instant::now();
        let enter = press(KeyCode::Enter, KeyModifiers::NONE);
        let mut typed = ComposerPasteBuffer::new();
        let (text, passes) = split_session_key(&mut typed, enter, None, now);
        assert!(text.is_empty() && passes);
        let mut pasting = ComposerPasteBuffer::new();
        for ch in ['a', 'b'] {
            pasting.observe_expected(press(KeyCode::Char(ch), KeyModifiers::NONE), now, None);
        }
        let (text, passes) = split_session_key(&mut pasting, enter, None, now);
        assert!(text.is_empty() && !passes);

        // A held click must not hold what is typed after it; a held key must.
        let click = || mouse(MouseEventKind::Down(MouseButton::Left));
        assert!(!holds_input(&None) && !holds_input(&Some(Vec::new())));
        assert!(!holds_input(&Some(vec![click(), mouse(MouseEventKind::Up(MouseButton::Left))])));
        assert!(holds_input(&Some(vec![click(), key(KeyCode::Enter, KeyModifiers::NONE)])));

        let mut state = starting_state();
        let mut held = Vec::new();
        for event in [
            key(KeyCode::Enter, KeyModifiers::NONE),
            release('a'),
            key(KeyCode::Char('★'), KeyModifiers::NONE),
        ] {
            hold_for_session(&mut held, &mut state, event);
        }
        let held = held
            .into_iter()
            .map(|event| match event {
                Ok(Event::Key(key)) => (key.code, key.kind),
                other => panic!("{other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            held,
            [
                (KeyCode::Enter, KeyEventKind::Press),
                (KeyCode::Char('★'), KeyEventKind::Press),
            ]
        );
    }

    #[test]
    fn clipboard_image_shortcuts_accept_control_v_and_alt_v() {
        assert!(is_clipboard_image_shortcut(&press(
            KeyCode::Char('v'),
            KeyModifiers::CONTROL,
        )));
        assert!(is_clipboard_image_shortcut(&press(
            KeyCode::Char('V'),
            KeyModifiers::ALT | KeyModifiers::SHIFT,
        )));
        assert!(!is_clipboard_image_shortcut(&press(
            KeyCode::Char('v'),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn ctrl_backspace_deletes_a_composer_selection() {
        assert!(is_selection_delete_key(&press(
            KeyCode::Backspace,
            KeyModifiers::CONTROL,
        )));
        assert!(is_selection_delete_key(&press(
            KeyCode::Char('\u{8}'),
            KeyModifiers::NONE,
        )));
    }

    #[test]
    fn clipboard_text_paste_keeps_joined_emoji_and_discards_duplicate_events() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();
        let text = "확인 👨‍👩‍👧‍👦 ✈️";

        assert!(apply_clipboard_text_paste(
            &mut state,
            &mut buffer,
            text,
            Instant::now(),
        ));
        assert_eq!(state.editor.text(), text);
        assert!(buffer.take_discarded_paste(text));
        assert!(!buffer.take_discarded_paste(text));
    }

    #[test]
    fn empty_clipboard_text_is_not_applied() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();

        assert!(!apply_clipboard_text_paste(
            &mut state,
            &mut buffer,
            "",
            Instant::now(),
        ));
        assert!(state.editor.text().is_empty());
    }

    #[test]
    fn first_surrogate_pair_key_applies_the_full_clipboard_emoji() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();
        let text = "👨‍👩‍👧‍👦";
        let key = press(KeyCode::Char('👨'), KeyModifiers::NONE);

        assert!(apply_fragile_clipboard_paste(
            &mut state,
            &mut buffer,
            &key,
            Some(text),
            Instant::now(),
        ));
        assert_eq!(state.editor.text(), text);
        assert!(buffer.take_discarded_paste(text));
    }

    #[test]
    fn ordinary_clipboard_text_does_not_take_the_emoji_fallback() {
        assert!(!fragile_clipboard_text("ordinary text"));
        assert!(fragile_clipboard_text("✈️"));
    }

    #[test]
    fn clicking_the_fast_status_reading_toggles_fast_mode() {
        let mut state = state_with_a_model();
        state.set_fast_mode(false);

        let action = pick_action(&mut state, Pick::FastMode);

        assert!(matches!(action, Action::SetFast(true)));
        assert!(state.view().overlay.is_none());
    }

    #[test]
    fn clicking_the_vibe_badge_cycles_and_persists_the_next_mode() {
        let mut state = starting_state();

        for expected in [VibeMode::SuperVibe, VibeMode::Normal, VibeMode::Vibe] {
            let action = pick_action(&mut state, Pick::VibeMode);
            assert!(matches!(action, Action::PersistVibeDisplayModes { .. }));
            assert_eq!(state.vibe_mode(), expected);
        }
        assert!(state.view().overlay.is_none());
    }

    #[test]
    fn clicking_scroll_to_bottom_requests_the_local_scroll_action() {
        let mut state = starting_state();

        assert!(matches!(
            pick_action(&mut state, Pick::ScrollToBottom),
            Action::ScrollToBottom
        ));
    }

    #[test]
    fn clicking_a_recent_prompt_requests_its_transcript_jump() {
        let mut state = starting_state();

        assert!(matches!(
            pick_action(&mut state, Pick::Prompt(42)),
            Action::ScrollToPrompt(42)
        ));
    }

    #[test]
    fn clicking_the_prompt_section_title_toggles_its_rows() {
        let mut state = starting_state();
        assert!(state.view().side_panel_prompts_expanded);

        assert!(matches!(
            pick_action(&mut state, Pick::PromptSection),
            Action::Tick(true)
        ));
        assert!(!state.view().side_panel_prompts_expanded);

        pick_action(&mut state, Pick::PromptSection);
        assert!(state.view().side_panel_prompts_expanded);
    }

    #[test]
    fn clicking_integration_section_titles_toggles_their_rows() {
        let mut state = starting_state();
        let codex = || "Codex".to_owned();

        assert!(
            state
                .view()
                .side_panel_integrations
                .iter()
                .find(|view| view.provider == "Codex")
                .is_some_and(|view| view.mcp_expanded && view.plugins_expanded)
        );

        assert!(matches!(
            pick_action(&mut state, Pick::McpSection(codex())),
            Action::Tick(true)
        ));
        assert!(matches!(
            pick_action(&mut state, Pick::PluginSection(codex())),
            Action::Tick(true)
        ));
        assert!(
            state
                .view()
                .side_panel_integrations
                .iter()
                .find(|view| view.provider == "Codex")
                .is_some_and(|view| !view.mcp_expanded && !view.plugins_expanded)
        );
    }

    #[test]
    fn clicking_a_markdown_link_requests_the_platform_handler() {
        let mut state = starting_state();

        assert!(matches!(
            pick_action(
                &mut state,
                Pick::OpenLink("file:///C:/Temp/preview.html".to_owned())
            ),
            Action::OpenUrl(ref target) if target == "file:///C:/Temp/preview.html"
        ));
    }

    #[test]
    fn context_click_links_never_request_clipboard_paste() {
        for target in ["file:///C:/Temp/a.md", "https://example.com", "C:/Temp/a.md"] {
            let mut output = Vec::new();
            assert!(matches!(
                context_click_action(Some(Pick::OpenLink(target.to_owned())), &mut output),
                Action::OpenLinkDirectory(ref value) if value == target
            ));
            assert_eq!(output, b"\x1b]777;devez-context-link-v1\x07");
        }
        for pick in [None, Some(Pick::History(1))] {
            let mut output = Vec::new();
            assert!(matches!(context_click_action(pick, &mut output), Action::Tick(false)));
            assert_eq!(output, b"\x1b]777;devez-context-paste-v1\x07");
        }
    }

    #[test]
    fn executable_link_targets_are_detected() {
        for target in [
            "C:/tmp/a.bat",
            "file:///C:/x/run.CMD",
            "src/app.js",
            "src/app.js:12",
            "app.js:12",
            "run.bat:3:1",
            "C:/tmp/a.bat.",
            "file:///C:/x/run.cmd.",
            "a.bat.",
            "C:a.bat",
            "c:a.CMD:3",
            "<C:/tmp/a.exe>",
            "tool.Ps1",
        ] {
            assert!(is_executable_link_target(target), "{target}");
        }
        for target in [
            "https://x/a.exe",
            "mailto:a@b.c",
            "src/main.rs",
            "C:/tmp/dir",
            "file:///C:/x/readme.md",
            "README",
            "tel:5551234",
        ] {
            assert!(!is_executable_link_target(target), "{target}");
        }
    }

    #[test]
    fn context_click_directories_resolve_file_urls_paths_and_missing_files() {
        let cwd = std::env::current_dir().unwrap();
        let file = cwd.join("Cargo.toml");
        assert_eq!(link_directory(&file.to_string_lossy(), &cwd).unwrap(), Some(cwd.clone()));
        assert_eq!(link_directory("Cargo.toml", &cwd).unwrap(), Some(cwd.clone()));
        let uri = reqwest::Url::from_file_path(&file).unwrap().to_string();
        assert_eq!(link_directory(&format!("{uri}:12:3"), &cwd).unwrap(), Some(cwd.clone()));
        assert_eq!(link_directory(&cwd.to_string_lossy(), &cwd).unwrap(), Some(cwd.clone()));
        assert_eq!(link_directory("not-created-file.md", &cwd).unwrap(), Some(cwd.clone()));
        assert_eq!(link_directory("Cargo.toml:12", &cwd).unwrap(), Some(cwd.clone()));
        assert_eq!(link_directory("app.js:12:3", &cwd).unwrap(), Some(cwd.clone()));
        assert!(link_directory("missing-parent-for-context-test/file.md", &cwd).is_err());
        for url in [
            "https://example.com/a.md",
            "mailto:test@example.com",
            "ftp://example.com/a",
            "tel:5551234",
            "localhost:3000",
        ] {
            assert_eq!(link_directory(url, &cwd).unwrap(), None);
        }
        assert!(link_directory("file:///%ZZ", &cwd).is_err());
        let spaced = cwd.join("한글 공백#%.md");
        let encoded = reqwest::Url::from_file_path(spaced).unwrap().to_string();
        assert_eq!(link_directory(&encoded, &cwd).unwrap(), Some(cwd));
    }

    #[test]
    fn clicking_shell_badge_cycles_the_global_mode() {
        let mut state = starting_state();
        let before = state.shell_display_mode();

        let action = pick_action(&mut state, Pick::ShellDisplayMode);

        assert!(matches!(action, Action::PersistVibeDisplayModes { .. }));
        assert_ne!(state.shell_display_mode(), before);
    }

    /// The effort picker only has rows once a model has published its tiers, so
    /// the state a reading is clicked on carries one.
    fn state_with_a_model() -> AppState {
        AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            vec![ModelInfo {
                id: "gpt-5.6-sol".to_owned(),
                model: "gpt-5.6-sol".to_owned(),
                display_name: "GPT-5.6 Sol".to_owned(),
                efforts: ["low", "high"]
                    .into_iter()
                    .map(|id| EffortInfo { id: id.to_owned() })
                    .collect(),
                default_effort: "high".to_owned(),
                is_default: true,
                context_window: None,
                fast_service_tier: Some("priority".to_owned()),
                supports_auto_mode: false,
                hidden: false,
            }],
            "gpt-5.6-sol",
            None,
        )
    }

    #[test]
    fn split_focus_routes_input_and_thread_events_to_the_matching_pane() {
        let mut main = state_with_a_model();
        main.thread_id = "main-thread".to_owned();
        let mut btw = Some(main.forked_side_state(
            "btw-thread".to_owned(),
            main.cwd.clone(),
            main.selected_model_name(),
            Some(main.selected_effort()),
        ));

        focused_state_mut(&mut main, &mut btw, SplitFocus::Main)
            .editor
            .set_text("main");
        focused_state_mut(&mut main, &mut btw, SplitFocus::Btw)
            .editor
            .set_text("btw");

        assert_eq!(main.editor.text(), "main");
        assert_eq!(btw.as_ref().expect("BTW pane").editor.text(), "btw");
        assert_eq!(
            event_thread_id(&json!({ "threadId": "btw-thread" })),
            Some("btw-thread")
        );
        assert_eq!(
            event_thread_id(&json!({ "turn": { "threadId": "main-thread" } })),
            Some("main-thread")
        );
    }

    #[test]
    fn btw_completion_after_close_keeps_the_main_turn_running() {
        let mut main = state_with_a_model();
        main.thread_id = "main-thread".to_owned();
        main.set_turn_started("main-turn".to_owned());
        for _ in 0..2 {
            let mut btw = Some(main.forked_side_state(
                "btw-thread".to_owned(),
                main.cwd.clone(),
                main.selected_model_name(),
                Some(main.selected_effort()),
            ));
            btw.as_mut().unwrap().set_turn_started("btw-turn".to_owned());
            let action = focused_state_mut(&mut main, &mut btw, SplitFocus::Btw)
                .handle_key(KeyEvent::from(KeyCode::Esc));
            assert!(matches!(action, Action::ReturnFromSide));
            drop(btw.take());
            // Completion can already be queued when unsubscribe returns. Both
            // supported thread-id locations must stay isolated after closing.
            for params in [
                json!({ "threadId": "btw-thread", "turn": { "id": "btw-turn" } }),
                json!({ "turn": { "threadId": "btw-thread", "id": "btw-turn" } }),
            ] {
                main.handle_notification("turn/completed", &params);
                assert!(main.host_turn_busy());
                assert_eq!(main.turn_id.as_deref(), Some("main-turn"));
            }
        }
        main.handle_notification(
            "turn/completed",
            &json!({ "threadId": "main-thread", "turn": { "id": "main-turn" } }),
        );
        assert!(!main.host_turn_busy());
    }

    #[test]
    fn shift_tab_switches_btw_focus_while_plain_tab_cycles_the_agent() {
        let back_tab = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
        let shifted_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);
        assert_eq!(
            btw_focus_after_key(true, SplitFocus::Main, &back_tab),
            Some(SplitFocus::Btw)
        );
        assert_eq!(
            btw_focus_after_key(true, SplitFocus::Btw, &shifted_tab),
            Some(SplitFocus::Main)
        );
        assert_eq!(
            btw_focus_after_key(false, SplitFocus::Main, &back_tab),
            None
        );

        let plain_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE);
        assert_eq!(
            btw_focus_after_key(true, SplitFocus::Main, &plain_tab),
            None
        );
        let mut state = state_with_a_model();
        state.handle_key(plain_tab);
        assert_eq!(
            state.view().composer_mode.expect("composer mode").agent,
            agent::AgentMode::Planner
        );
    }

    #[test]
    fn btw_temporarily_collapses_and_restores_the_main_plan() {
        let mut main = state_with_a_model();
        main.handle_notification(
            "turn/plan/updated",
            &json!({ "plan": [{ "step": "check", "status": "inProgress" }] }),
        );
        assert_eq!(main.plan_summary_expanded(), Some(true));

        let mut saved = collapse_main_plan_for_btw(&mut main);
        assert_eq!(saved, Some(true));
        assert_eq!(main.plan_summary_expanded(), Some(false));

        restore_main_plan_after_btw(&mut main, &mut saved);
        assert_eq!(main.plan_summary_expanded(), Some(true));
        assert_eq!(saved, None);

        main.set_plan_summary_expanded(false);
        let mut saved = collapse_main_plan_for_btw(&mut main);
        restore_main_plan_after_btw(&mut main, &mut saved);
        assert_eq!(main.plan_summary_expanded(), Some(false));
    }

    fn model(name: &str, default_effort: &str, is_default: bool, efforts: &[&str]) -> ModelInfo {
        ModelInfo {
            id: name.to_owned(),
            model: name.to_owned(),
            display_name: name.to_owned(),
            efforts: efforts
                .iter()
                .map(|id| EffortInfo {
                    id: (*id).to_owned(),
                })
                .collect(),
            default_effort: default_effort.to_owned(),
            is_default,
            context_window: None,
            fast_service_tier: None,
            supports_auto_mode: false,
            hidden: false,
        }
    }

    #[test]
    fn unavailable_codex_falls_back_unless_an_available_provider_was_requested() {
        assert!(!should_fallback_to_claude(false, None));
        assert!(should_fallback_to_claude(false, Some("gpt-5.6-sol")));
        assert!(!should_fallback_to_claude(false, Some("claude:sonnet")));
        assert!(!should_fallback_to_claude(
            false,
            Some("opencode:provider/model")
        ));
        assert!(!should_fallback_to_claude(true, None));
    }

    #[test]
    fn claude_is_the_default_provider_and_uses_its_catalog_default() {
        let models = vec![
            model("gpt-5.6-sol", "high", true, &["high"]),
            model("claude:opus", "high", false, &["high"]),
            model("claude:sonnet", "high", true, &["high"]),
        ];

        assert_eq!(preferred_claude_model(&models), Some("claude:sonnet"));
    }

    #[test]
    fn configured_codex_model_enables_codex_startup_but_claude_does_not() {
        let codex = requested_startup_model(None, "model = \"gpt-5.6-sol\"\n");
        let claude = requested_startup_model(None, "model = \"claude:sonnet\"\n");
        let fresh = requested_startup_model(None, "");

        assert!(codex.is_some_and(is_codex_model));
        assert!(!claude.is_some_and(is_codex_model));
        assert!(fresh.is_none());
    }

    #[test]
    fn shifted_arrows_change_models_before_fullscreen_scrolling() {
        let mut state = AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            vec![
                model("gpt-5.6-sol", "high", true, &["low", "high"]),
                model("gpt-5.6-terra", "high", false, &["low", "high"]),
            ],
            "gpt-5.6-sol",
            Some("high"),
        );
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);

        let action = apply_composer_inputs_with_scroll(
            &mut state,
            &mut renderer,
            vec![ComposerInput::Key(press(
                KeyCode::Down,
                KeyModifiers::SHIFT,
            ))],
        );

        assert!(matches!(action, Action::None));
        assert_eq!(state.selected_model_name(), "gpt-5.6-terra");
    }

    #[test]
    fn up_moves_through_wrapped_composer_rows_before_recalling_history() {
        let mut state = starting_state();
        state.editor.set_text("remembered prompt");
        state.editor.take_for_submit();
        state.editor.set_text("abcdefghijkl");
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        renderer.set_composer_navigation_layout_for_test(&state.editor, 18);

        apply_composer_inputs_with_scroll(
            &mut state,
            &mut renderer,
            vec![ComposerInput::Key(press(KeyCode::Up, KeyModifiers::NONE))],
        );
        assert_eq!(state.editor.text(), "abcdefghijkl");
        assert_eq!(state.editor.display_cursor(), 2);
        assert_eq!(state.editor.history_position(), None);

        apply_composer_inputs_with_scroll(
            &mut state,
            &mut renderer,
            vec![ComposerInput::Key(press(KeyCode::Up, KeyModifiers::NONE))],
        );
        assert_eq!(state.editor.text(), "remembered prompt");
        assert!(state.editor.history_position().is_some());
    }

    /// 하단 작업 알약을 고른 동안 알약 키는 입력창과 화면보다 먼저 알약이 받고, 다른 키나
    /// 누름, 휠, 붙여넣기는 선택을 푼다. 마우스 이동과 키 뗌은 선택을 지킨다.
    #[test]
    fn the_task_pill_takes_its_keys_first_and_lets_go_of_other_input() {
        let mut state = starting_state();
        state.handle_notification(
            "turn/subagents/updated",
            &json!({ "subagents": [{ "id": "a", "name": "Bash", "backgroundTask": true }] }),
        );
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let key = |code: KeyCode, modifiers: KeyModifiers| Some(Ok(Event::Key(press(code, modifiers))));
        let mouse = |kind: MouseEventKind| {
            Some(Ok(Event::Mouse(MouseEvent { kind, column: 0, row: 0, modifiers: KeyModifiers::NONE })))
        };
        let pick = |state: &mut AppState, renderer: &mut Renderer| {
            apply_composer_inputs_with_scroll(
                state,
                renderer,
                vec![ComposerInput::Key(press(KeyCode::Down, KeyModifiers::NONE))],
            );
        };

        // 지난 화면에 알약이 없으면 고르지 않는다.
        assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &key(KeyCode::Down, KeyModifiers::NONE)).is_none());
        pick(&mut state, &mut renderer);
        assert!(!state.task_pill_focused());

        renderer.show_background_tasks_for_test();
        assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &key(KeyCode::Down, KeyModifiers::NONE)).is_none());
        pick(&mut state, &mut renderer);
        assert!(state.task_pill_focused());
        let release = Some(Ok(Event::Key(KeyEvent::new_with_kind(
            KeyCode::Down,
            KeyModifiers::NONE,
            KeyEventKind::Release,
        ))));
        assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &release).is_none());
        assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &mouse(MouseEventKind::Moved)).is_none());
        assert!(state.task_pill_focused(), "a key release and a pointer move keep the pill");
        assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &key(KeyCode::Down, KeyModifiers::NONE)).is_some());

        for input in [
            mouse(MouseEventKind::Down(MouseButton::Left)),
            mouse(MouseEventKind::ScrollUp),
            Some(Ok(Event::Paste("text".to_owned()))),
            key(KeyCode::PageUp, KeyModifiers::NONE),
            key(KeyCode::Char('v'), KeyModifiers::CONTROL),
            key(KeyCode::Tab, KeyModifiers::NONE),
        ] {
            pick(&mut state, &mut renderer);
            assert!(state.task_pill_focused());
            assert!(task_pill_input(&mut state, &renderer, SplitFocus::Main, &input).is_none());
            assert!(!state.task_pill_focused(), "{input:?} lets go of the pill");
        }

        // 버퍼를 거친 ↑도 커서를 옮기지 않고 선택만 푼다.
        state.editor.set_text("a
b");
        renderer.set_composer_navigation_layout_for_test(&state.editor, 40);
        let end = state.editor.display_cursor();
        pick(&mut state, &mut renderer);
        assert!(state.task_pill_focused());
        apply_composer_inputs_with_scroll(
            &mut state,
            &mut renderer,
            vec![ComposerInput::Key(press(KeyCode::Up, KeyModifiers::NONE))],
        );
        assert!(!state.task_pill_focused());
        assert_eq!(state.editor.display_cursor(), end);

        pick(&mut state, &mut renderer);
        let enter = task_pill_input(&mut state, &renderer, SplitFocus::Main, &key(KeyCode::Enter, KeyModifiers::NONE));
        assert!(enter.is_some());
        assert_eq!(state.view().overlay.expect("the task window").title, "Shell details");
    }

    /// Alt+P opens the docked panel and shuts it again, without ever leaving a
    /// stray letter in the composer.
    #[test]
    fn alt_p_opens_and_shuts_the_side_panel_without_editing_the_composer() {
        let mut state = AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            vec![model("gpt-5.6-sol", "high", true, &["low", "high"])],
            "gpt-5.6-sol",
            Some("high"),
        );
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        // Goes through the paste burst buffer, which is what swallows a bare
        // printable key before the shortcut branches ever run.
        let mut paste = ComposerPasteBuffer::new();
        let now = Instant::now();
        let press_alt_p =
            |state: &mut AppState, renderer: &mut Renderer, paste: &mut ComposerPasteBuffer| {
                observe_composer_key_with_scroll(
                    state,
                    renderer,
                    paste,
                    press(KeyCode::Char('p'), KeyModifiers::ALT),
                    now,
                );
            };

        press_alt_p(&mut state, &mut renderer, &mut paste);
        assert!(state.side_panel_open());
        assert!(state.editor.text().is_empty());

        press_alt_p(&mut state, &mut renderer, &mut paste);
        assert!(!state.side_panel_open());
        assert!(state.editor.text().is_empty());
    }

    /// The slash command is the same toggle as Alt+P: the width now belongs to
    /// the panel's own [◀]/[▶] buttons.
    #[test]
    fn the_side_panel_slash_command_toggles_the_panel() {
        let mut state = AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            vec![model("gpt-5.6-sol", "high", true, &["low", "high"])],
            "gpt-5.6-sol",
            Some("high"),
        );

        state.run_slash_command("/side-panel");
        assert!(state.side_panel_open());
        assert!(state.view().overlay.is_none());

        state.run_slash_command("/side-panel");
        assert!(!state.side_panel_open());
    }

    /// The header buttons step the width by 12 columns, never below the opening
    /// width and never so wide that the conversation drops under it.
    #[test]
    fn the_panel_width_buttons_step_by_twelve_within_the_conversation_floor() {
        let mut state = AppState::new(
            String::new(),
            ".".to_owned(),
            "tester".to_owned(),
            vec![model("gpt-5.6-sol", "high", true, &["low", "high"])],
            "gpt-5.6-sol",
            Some("high"),
        );
        state.toggle_side_panel();
        assert_eq!(state.side_panel_width(), 48);

        // 48 already sits at the floor, so narrowing writes nothing.
        assert!(matches!(
            state.adjust_side_panel_width(-1, 200),
            Action::None
        ));

        assert!(matches!(
            state.adjust_side_panel_width(1, 200),
            Action::PersistSidePanelWidth(60)
        ));
        assert_eq!(state.side_panel_width(), 60);

        // 120 columns leave room for 60 beside a 48-column conversation, but not
        // for 72, so the next click is refused rather than squeezing the chat.
        assert!(matches!(
            state.adjust_side_panel_width(1, 120),
            Action::None
        ));
        assert_eq!(state.side_panel_width(), 60);

        assert!(matches!(
            state.adjust_side_panel_width(-1, 120),
            Action::PersistSidePanelWidth(48)
        ));
    }

    #[test]
    fn control_down_returns_a_scrolled_fullscreen_transcript_to_the_latest_row() {
        let renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);

        assert_eq!(
            scroll_request(&renderer, &press(KeyCode::Down, KeyModifiers::CONTROL)),
            Some(isize::MIN)
        );
    }

    #[test]
    fn only_alt_arrows_jump_between_prompts() {
        let renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        let request = |code, modifiers| prompt_jump_request(&renderer, &press(code, modifiers));
        assert_eq!(request(KeyCode::Up, KeyModifiers::ALT), Some(true));
        assert_eq!(request(KeyCode::Down, KeyModifiers::ALT), Some(false));
        for modifiers in [KeyModifiers::NONE, KeyModifiers::CONTROL, KeyModifiers::ALT | KeyModifiers::SHIFT] {
            assert_eq!(request(KeyCode::Up, modifiers), None);
        }
        assert_eq!(request(KeyCode::Left, KeyModifiers::ALT), None);
        let inline = Renderer::new(ThemeKind::Dark, RenderMode::Inline);
        assert_eq!(prompt_jump_request(&inline, &press(KeyCode::Up, KeyModifiers::ALT)), None);
    }

    #[test]
    fn page_keys_scroll_a_fullscreen_transcript_by_one_viewport() {
        let renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);

        assert_eq!(
            scroll_request(&renderer, &press(KeyCode::PageUp, KeyModifiers::NONE)),
            Some(renderer.page_rows())
        );
        assert_eq!(
            scroll_request(&renderer, &press(KeyCode::PageDown, KeyModifiers::NONE)),
            Some(-renderer.page_rows())
        );
    }

    #[test]
    fn codex_sign_in_is_needed_only_without_an_account_when_auth_is_required() {
        // Codex 0.174 answers this for both a missing and an expired login.
        let signed_out = json!({ "account": null, "requiresOpenaiAuth": true });
        assert!(codex_needs_sign_in(&signed_out));
        let signed_in = json!({
            "account": { "type": "chatgpt", "email": "dev@example.invalid" },
            "requiresOpenaiAuth": true
        });
        assert!(!codex_needs_sign_in(&signed_in));
        // A local provider needs no OpenAI account at all.
        assert!(!codex_needs_sign_in(&json!({ "account": null, "requiresOpenaiAuth": false })));
    }

    #[test]
    fn codex_account_error_notice_names_the_cause_and_keeps_the_detail() {
        let routing = "account/read: workspace routing discovery timed out (-32603)";
        let notice = codex_account_error_notice(routing);
        assert!(notice.contains(routing));
        assert!(notice.contains("워크스페이스") || notice.contains("workspace info"));
        let other = codex_account_error_notice("account/read: boom (-32603)");
        assert_ne!(notice.lines().next(), other.lines().next());
    }

    #[test]
    fn startup_model_uses_the_configured_model_and_effort_before_first_draw() {
        let models = vec![
            model("gpt-5.6-sol", "low", true, &["low", "high"]),
            model("gpt-5.6-terra", "high", false, &["low", "high"]),
        ];

        let selection = resolve_startup_model(
            &models,
            None,
            None,
            "model = \"gpt-5.6-terra\"\nmodel_reasoning_effort = \"high\"\n",
        )
        .expect("a valid Codex config should resolve");

        assert_eq!(selection.model, "gpt-5.6-terra");
        assert_eq!(selection.effort, "high");
    }

    #[test]
    fn startup_model_cli_options_override_the_configured_defaults() {
        let models = vec![
            model("gpt-5.6-sol", "low", true, &["low", "high"]),
            model("gpt-5.6-terra", "high", false, &["low", "high"]),
        ];

        let selection = resolve_startup_model(
            &models,
            Some("sol"),
            Some("high"),
            "model = \"gpt-5.6-terra\"\nmodel_reasoning_effort = \"low\"\n",
        )
        .expect("CLI values should take precedence");

        assert_eq!(selection.model, "gpt-5.6-sol");
        assert_eq!(selection.effort, "high");
    }

    #[test]
    fn startup_model_ignores_an_unsupported_configured_effort() {
        let models = vec![model("gpt-5.6-sol", "low", true, &["low"])];

        let selection =
            resolve_startup_model(&models, None, None, "model_reasoning_effort = \"xhigh\"\n")
                .expect("an obsolete config value should not prevent startup");

        assert_eq!(
            selection,
            StartupModelSelection {
                model: "gpt-5.6-sol".to_owned(),
                effort: "low".to_owned(),
            }
        );
    }

    #[test]
    fn startup_model_ignores_an_unknown_configured_model() {
        let models = vec![model("gpt-5.6-sol", "low", true, &["low"])];

        let selection = resolve_startup_model(
            &models,
            None,
            None,
            "model = \"retired-model\"\nmodel_reasoning_effort = \"low\"\n",
        )
        .expect("an obsolete configured model should fall back to the catalog default");

        assert_eq!(
            selection,
            StartupModelSelection {
                model: "gpt-5.6-sol".to_owned(),
                effort: "low".to_owned(),
            }
        );
    }

    #[test]
    fn config_value_write_params_include_the_required_merge_strategy() {
        assert_eq!(
            config_value_write_params("model", "gpt-5.6-sol"),
            json!({
                "keyPath": "model",
                "value": "gpt-5.6-sol",
                "mergeStrategy": "upsert"
            })
        );
        assert_eq!(
            config_value_write_params("shell_display_mode", "expand"),
            json!({
                "keyPath": "shell_display_mode",
                "value": "expand",
                "mergeStrategy": "upsert"
            })
        );
    }

    #[test]
    fn fresh_threads_include_the_model_and_effort_selected_before_first_prompt() {
        let params = new_thread_params(
            "C:\\repo",
            Some("gpt-5.6-terra"),
            None,
            "startup",
            "low",
            "default",
            "high",
        );

        assert_eq!(
            params
                .pointer("/developerInstructions")
                .and_then(Value::as_str),
            Some(DEVEZ_INSTRUCTIONS)
        );
        assert_eq!(
            params
                .pointer("/claudeDeveloperInstructions")
                .and_then(Value::as_str),
            Some(CLAUDE_DEVEZ_INSTRUCTIONS)
        );
        assert_eq!(
            params.pointer("/model").and_then(Value::as_str),
            Some("gpt-5.6-terra")
        );
        assert_eq!(
            params
                .pointer("/config/model_reasoning_effort")
                .and_then(Value::as_str),
            Some("high")
        );
    }

    #[test]
    fn fast_update_is_built_only_after_thread_start_binds_an_id() {
        assert!(fast_settings_update_params("", "priority").is_none());

        let params = fast_settings_update_params("thread-1", "priority")
            .expect("a bound thread can receive its Fast setting");
        assert_eq!(
            params.pointer("/threadId").and_then(Value::as_str),
            Some("thread-1")
        );
        assert_eq!(
            params.pointer("/serviceTier").and_then(Value::as_str),
            Some("priority")
        );
    }

    #[test]
    fn developer_instructions_leave_browser_tool_choice_to_the_tool_list() {
        for rules in [DEVEZ_INSTRUCTIONS, CLAUDE_DEVEZ_INSTRUCTIONS] {
            // 역할마다 두지 않고 여기 한 번만 두어야 모든 역할이 결과 전 보고를 미룬다.
            assert!(rules.contains("give the full answer or report only after the result arrives"));
            assert!(rules.contains("Bold the key conclusion of each answer"));
            assert!(rules.contains("`[Console]::OutputEncoding=[Text.Encoding]::UTF8;`"));
            assert!(!rules.contains("내장 브라우저 규칙"));
            assert!(!rules.contains("browser_*"));
            assert!(!rules.contains("Browser plugin"));
        }
        // 두 문장은 한 벌이다. 앞 문장만 넣은 시험에서는 Claude가 여전히 대기 문구만 남겼다.
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("since they are collapsed when the final answer is shown to the user"));
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("When that line ends the turn it is the final answer"));
    }

    #[test]
    fn resumed_threads_carry_the_current_rules() {
        let params = resume_thread_params("thread-1", &test_claude_settings());

        assert_eq!(
            params.pointer("/threadId").and_then(Value::as_str),
            Some("thread-1")
        );
        assert_eq!(
            params
                .pointer("/developerInstructions")
                .and_then(Value::as_str),
            Some(DEVEZ_INSTRUCTIONS)
        );
        assert_eq!(
            params
                .pointer("/claudeDeveloperInstructions")
                .and_then(Value::as_str),
            Some(CLAUDE_DEVEZ_INSTRUCTIONS)
        );
        assert!(params.get("initialTurnsPage").is_none());
        assert_eq!(params.get("excludeTurns"), Some(&json!(true)));
    }

    #[test]
    fn an_active_writer_resume_error_explains_how_to_retry() {
        let error = "thread/resume: thread 019ff007 already has an active writer (-32600)";

        assert_eq!(
            resume_error_message(error),
            "이 대화는 다른 Codex 창에서 사용 중입니다. 기존 대화를 닫은 뒤 다시 시도하세요."
        );
    }

    #[test]
    fn other_resume_errors_keep_the_runtime_message() {
        let error = "thread/resume: no rollout found for thread id 019ff007";

        assert_eq!(resume_error_message(error), error);
    }

    fn test_claude_settings() -> ClaudeSessionSettings {
        ClaudeSessionSettings {
            model: "claude:opus".to_owned(),
            effort: "xhigh".to_owned(),
            permission_mode: "auto".to_owned(),
        }
    }

    /// The saved default rides along as a fallback only: forcing it into `model`
    /// would outrank what the resumed thread's own turns ran on.
    #[test]
    fn a_resumed_thread_carries_the_saved_defaults_as_fallbacks() {
        let params = resume_thread_params("claude:session-1", &test_claude_settings());

        assert_eq!(
            params
                .pointer("/claudeFallbackModel")
                .and_then(Value::as_str),
            Some("claude:opus")
        );
        assert_eq!(
            params
                .pointer("/claudeFallbackEffort")
                .and_then(Value::as_str),
            Some("xhigh")
        );
        assert_eq!(
            params
                .pointer("/claudePermissionMode")
                .and_then(Value::as_str),
            Some("auto")
        );
        assert!(params.get("model").is_none());
        assert!(params.get("effort").is_none());
    }

    #[test]
    fn turn_context_omits_mode_notice_and_numeric_caps() {
        let context = turn_additional_context(agent::AgentMode::Standard, None);
        assert!(context.get("devez-vibe-mode").is_none());
        // Shared rules must not reintroduce numeric caps.
        for rules in [
            DEVEZ_INSTRUCTIONS,
            CLAUDE_DEVEZ_INSTRUCTIONS,
            KOREAN_RESPONSE_RULES,
        ] {
            assert!(!rules.contains("200자"));
            assert!(!rules.contains("200 characters"));
            assert!(!rules.contains("불릿 하나에 두 문장을 넘기지 않는다"));
            assert!(!rules.contains("수정이 셋을 넘으면"));
            assert!(!rules.contains("세 줄"));
        }
    }

    /// 공통 지침과 알림은 영어 한 벌이고, 한국어 응답 강제는 `/language`가 한국어일
    /// 때만 매 턴 붙는다. 영어 화면은 언어를 정하지 않고 앞선 한국어 규칙만 거둔다.
    #[test]
    fn korean_response_rules_follow_the_screen_language() {
        let language = |english| {
            language::set_english(english);
            let context = turn_additional_context(agent::AgentMode::Standard, None);
            context["devez-vibe-language"]["value"].as_str().unwrap().to_owned()
        };
        let korean = language(false);
        assert_eq!(korean, KOREAN_RESPONSE_RULES);
        for rule in [
            "첫 글자",
            "한글 음절",
            "description과 prompt는 한국어로",
            "앞선 답변이 영어여도",
            "`~했습니다.`",
        ] {
            assert!(korean.contains(rule), "{rule}");
        }
        assert_eq!(language(true), NO_RESPONSE_LANGUAGE_RULE);
        language::set_english(false);
        let hangul = |text: &str| text.chars().any(|c| ('가'..='힣').contains(&c));
        for shared in [
            DEVEZ_INSTRUCTIONS,
            CLAUDE_DEVEZ_INSTRUCTIONS,
            CODEX_QUESTION_INSTRUCTIONS,
            NO_RESPONSE_LANGUAGE_RULE,
        ] {
            assert!(!hangul(shared), "{shared}");
        }
        for enabled in [true, false] {
            assert!(!hangul(auto_knowledge_context(enabled)["value"].as_str().unwrap()));
        }
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("lowercase English letters, digits, and underscores"));
    }

    /// The role travels as its own application context key on every turn,
    /// Builder included.
    #[test]
    fn the_turn_carries_the_selected_role() {
        let planner = turn_additional_context(agent::AgentMode::Planner, None);
        let block = planner
            .pointer("/devez-vibe-agent/value")
            .and_then(Value::as_str)
            .expect("a specialized turn names its role");
        assert!(block.starts_with("<devez-vibe-agent mode=\"planner\""));
        assert_eq!(
            planner
                .pointer("/devez-vibe-agent/kind")
                .and_then(Value::as_str),
            Some("application")
        );

        let builder = turn_additional_context(agent::AgentMode::Standard, None);
        assert!(
            builder
                .pointer("/devez-vibe-agent/value")
                .and_then(Value::as_str)
                .is_some_and(|block| block.contains("mode=\"builder\""))
        );
    }

    #[test]
    fn auto_knowledge_badge_and_startup_allow_the_picker_without_a_thread() {
        let mut state = starting_state();
        assert!(matches!(pick_action(&mut state, Pick::AutoKnowledge), Action::None));
        assert_eq!(state.view().overlay.unwrap().title, "Auto Knowledge");
        let action = state.click_effort_step(0);
        assert!(state.auto_knowledge());
        assert!(matches!(hold_until_thread(&mut state, action, &mut None), Some(Action::PersistAutoKnowledge(true))));
    }

    #[test]
    fn auto_knowledge_context_replaces_on_with_off_and_always_reads_the_index() {
        for enabled in [true, false, true] {
            let context = turn_additional_context(agent::AgentMode::Standard, Some(enabled));
            let instruction = context["devez-vibe-knowledge"]["value"].as_str().unwrap();
            assert!(instruction.contains(if enabled { "auto-knowledge is now On" } else { "auto-knowledge is now Off" }));
            assert!(instruction.contains("replaces any earlier auto-knowledge state instruction"));
            assert_eq!(instruction.contains("recurring mistakes"), enabled);
            assert_eq!(instruction.contains("recording instructions no longer apply"), !enabled);
            for key in ["devez-vibe-rules", "claude-devez-vibe-rules"] {
                assert!(context[key]["value"].as_str().unwrap().contains("read .knowledge/knowledge-index.md first"));
            }
        }
    }

    #[test]
    fn every_turn_restates_the_rules() {
        let context = turn_additional_context(agent::AgentMode::Standard, None);

        assert_eq!(
            context
                .pointer("/devez-vibe-rules/value")
                .and_then(Value::as_str),
            Some(DEVEZ_INSTRUCTIONS)
        );
        assert_eq!(
            context
                .pointer("/devez-vibe-rules/kind")
                .and_then(Value::as_str),
            Some("application")
        );
        assert_eq!(
            context
                .pointer("/claude-devez-vibe-rules/value")
                .and_then(Value::as_str),
            Some(CLAUDE_DEVEZ_INSTRUCTIONS)
        );
        // Both providers hold the full rules already, so no turn repeats them as a reminder.
        assert!(context.get("codex-devez-vibe-reminder").is_none());
        assert!(context.get("claude-devez-vibe-reminder").is_none());
        // Check provider-specific delivery, not the obsolete wording of the rules.
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("TaskCreate"));
        // The question window is for picking among alternatives. The Planner's execution
        // approval offers three, so its automatic handoff still goes through the window.
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("Ask for a choice between alternatives with AskUserQuestion"));
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("ask in the last sentence instead when it is a yes-or-no approval"));
        assert!(!CLAUDE_DEVEZ_INSTRUCTIONS.contains("update_plan"));
        assert!(DEVEZ_INSTRUCTIONS.contains("update_plan"));
        assert!(!DEVEZ_INSTRUCTIONS.contains("TaskCreate"));
        // SDK sessions stop a background command after 30 minutes unless the
        // call sets a longer timeout; the terminal CLI has no such limit.
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("run_in_background"));
        assert!(!DEVEZ_INSTRUCTIONS.contains("run_in_background"));
        // A finished file follows the user's browser, not one Devez Vibe picks for them.
        assert!(CLAUDE_DEVEZ_INSTRUCTIONS.contains("in their default browser unless they name another"));
        for rules in [DEVEZ_INSTRUCTIONS, CLAUDE_DEVEZ_INSTRUCTIONS] {
            // Until then it is checked out of sight, where chrome-mcp.mjs opens local files.
            assert!(rules.contains("load local files in a headless Chrome the user can't see"));
            assert!(rules.contains("after every check has passed"));
            // Every session opens its own work URL. No spare tab is available.
            assert!(rules.contains("Open your own tab with new_page and work only in tabs you opened"));
            assert!(rules.contains("Pass the task URL directly on the first call"));
            assert!(!rules.contains("start tab"));
            assert!(rules.contains("never resize_page"));
            // Killing the Chrome a script started misses it when that script runs elevated.
            assert!(rules.contains("close every tab, browser, and server you opened"));
            assert!(rules.contains("start Chrome with --do-not-de-elevate"));
            assert!(!rules.contains("200자"));
        }
        // A separate browser opens on about:blank. The rule is one more browser bullet
        // naming its servers once; its placement is checked in app_server.rs.
        assert_eq!(SEPARATE_CHROME_RULE.matches("{servers}").count(), 1);
        assert!(SEPARATE_CHROME_RULE.starts_with("- ") && SEPARATE_CHROME_RULE.ends_with(".\n"));
        assert_eq!(SEPARATE_CHROME_RULE.lines().count(), 1);
        for word in ["list_pages", "about:blank", "navigate_page", "new_page", "local files in a visible window"] {
            assert!(SEPARATE_CHROME_RULE.contains(word), "{word}");
        }
    }

    #[test]
    fn worktree_keeps_history_and_queues_requests_for_the_fork() {
        let mut state = starting_state();
        let model = state.selected_model_name().to_owned();
        let effort = state.selected_effort().to_owned();
        let cwd = "C:/repo.worktrees/main-worktree-1";
        state.attach_thread("parent-thread".to_owned(), "C:/repo".to_owned(), &model, Some(&effort));
        state.push_notice(BlockKind::Assistant, "이전 답변", "유지할 대화 내용");
        let params = worktree_fork_params(&state, Path::new(cwd));
        assert_eq!(params["threadId"], "parent-thread");
        assert_eq!(params["cwd"], cwd);
        assert_eq!(params["ephemeral"], false);
        assert_eq!(params["model"], model);
        assert_eq!(params["effort"], effort);
        assert_eq!(params["config"]["model_reasoning_effort"], effort);
        state.attach_thread(String::new(), cwd.to_owned(), &model, Some(&effort));
        state.begin_thread_switch();
        assert!(state.drain_committed().iter().any(|block| block.body == "유지할 대화 내용"));
        assert!(state.thread_pending());
        assert_eq!(state.cwd, cwd);
        assert_eq!(state.selected_model_name(), model);
        state.set_host_loading(true);
        state.handle_paste("파일을 확인해줘");
        let submit = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
        let mut queued = None;
        assert!(hold_until_thread(&mut state, submit, &mut queued).is_none());
        assert_eq!(queued.as_deref(), Some("파일을 확인해줘"));
        assert!(state.thread_pending());
        assert_eq!(state.cwd, cwd);
        for provider in ["gpt-5.6-sol", "claude:sonnet"] {
            let params = new_thread_params(&state.cwd, Some(provider), None, "clear", "low", "default", &effort);
            assert_eq!(params["cwd"], cwd);
            assert_eq!(params["model"], provider);
        }
    }

    #[test]
    fn new_thread_params_include_selected_response_length() {
        let params = new_thread_params("C:\\repo", None, None, "startup", "low", "default", "max");

        assert_eq!(
            params
                .pointer("/config/model_verbosity")
                .and_then(Value::as_str),
            Some("low")
        );
        assert_eq!(params.get("effort").and_then(Value::as_str), Some("max"));
    }

    #[test]
    fn applying_a_failed_integration_catalogue_reports_every_failure() {
        let mut state = starting_state();
        let error = apply_integrations(
            &mut state,
            IntegrationCatalog {
                model: "gpt-5.6-sol".to_owned(),
                skills: Err("skills offline".to_owned()),
                plugins: Err("plugins offline".to_owned()),
                apps: Err("apps offline".to_owned()),
                mcp: Err("mcp offline".to_owned()),
            },
        )
        .expect_err("all four catalogue requests failed");

        assert_eq!(
            error.to_string(),
            "Skill 조회 실패: skills offline; 플러그인 조회 실패: plugins offline; App 조회 실패: apps offline; MCP 조회 실패: mcp offline"
        );
    }

    #[test]
    fn app_catalogue_uses_only_a_codex_backing_thread() {
        let backing = Some("018f3f2a-7298-7b55-9ec0-0d9bf34ac123".to_owned());

        assert_eq!(
            app_thread_id_for_model("gpt-5.6-sol", backing.clone()),
            backing
        );
        assert_eq!(
            app_thread_id_for_model("claude:sonnet", Some("codex-id".to_owned())),
            None
        );
        assert_eq!(
            app_thread_id_for_model("opencode:anthropic/claude", Some("codex-id".to_owned())),
            None
        );
    }

    #[tokio::test]
    async fn initial_integration_refresh_does_not_block_event_loop() {
        let mut receiver = Some(start_background_catalogue(async {
            std::future::pending::<IntegrationCatalog>().await
        }));

        assert!(
            tokio::time::timeout(Duration::from_millis(10), recv_integrations(&mut receiver))
                .await
                .is_err(),
            "a pending catalogue fetch must not make the caller wait"
        );
    }

    #[tokio::test]
    async fn a_slow_plan_survives_other_events_and_newer_plans_cancel_it() {
        let mut state = starting_state();
        let (sender, receiver) = tokio::sync::oneshot::channel();
        state.reads.account = Some(async move { receiver.await.unwrap() }.boxed());
        state.reads.watch = Some(std::future::ready(Ok(json!({}))).boxed());
        assert!(matches!(state.reads.next().await, BackgroundRead::Watch(_)));
        assert!(state.reads.account.is_some());
        sender.send((None, None)).ok().unwrap();
        assert!(matches!(state.reads.next().await, BackgroundRead::Account(_)));
        assert!(state.reads.account.is_none());
        state.reads.account = Some(std::future::pending().boxed());
        state.set_account_plan(AccountPlan::default());
        assert!(state.reads.account.is_none());
    }

    #[tokio::test]
    async fn cost_restore_does_not_block_event_loop() {
        let mut receiver = Some(start_background_cost_restore("thread".to_owned(), || {
            std::thread::sleep(Duration::from_millis(50));
            None::<pricing::CostLedger>
        }));

        assert!(
            tokio::time::timeout(Duration::from_millis(10), recv_cost_restore(&mut receiver))
                .await
                .is_err(),
            "cost reconstruction must not make the caller wait"
        );
    }

    #[test]
    fn pasted_local_image_path_accepts_a_real_image_file() {
        let path =
            std::env::temp_dir().join(format!("devez-paste-image-{}.png", std::process::id()));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();

        let parsed = local_attachment_path_from_paste(&format!("{}\r\n", path.display()));

        assert_eq!(parsed.as_deref(), Some(path.as_path()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn pasted_devezcode_video_mention_is_an_attachment() {
        let path =
            std::env::temp_dir().join(format!("devez paste video {}.mp4", std::process::id()));
        std::fs::write(&path, b"video").unwrap();

        let parsed = local_attachment_path_from_paste(&format!("@{} ", path.display()));

        assert_eq!(parsed.as_deref(), Some(path.as_path()));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn attachment_paste_keeps_quoted_file_lists_together_and_mixed_text_intact() {
        let dir = std::env::temp_dir();
        let image = dir.join(format!("dvz list {}.png", std::process::id()));
        let video = dir.join(format!("dvz list {}.mp4", std::process::id()));
        fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
        fs::write(&video, b"video").unwrap();
        let (a, b) = (image.to_str().unwrap(), video.to_str().unwrap());
        for text in [
            format!("\"{a}\" \"{b}\""),
            format!("@\"{a}\" @\"{b}\" "),
            format!("@{a} @{b}"),
            format!("\"{a}\"\r\n\"{b}\""),
        ] {
            let mut state = starting_state();
            apply_terminal_paste(&mut state, &mut ComposerPasteBuffer::new(), &text);
            assert_eq!(state.view().composer_images, [a, b], "{text}");
            assert_eq!(state.editor.display_text(), "\u{fffc}\u{fffc}");
            state.handle_key(press(KeyCode::Char('z'), KeyModifiers::CONTROL));
            assert!(state.view().composer_images.is_empty());
            state.handle_key(press(KeyCode::Char('y'), KeyModifiers::CONTROL));
            assert_eq!(state.view().composer_images, [a, b]);
        }
        let mut state = starting_state();
        let mixed = format!("@{a}\n파일 확인");
        apply_direct_paste(&mut state, &mixed);
        assert_eq!(state.editor.text(), mixed);
        assert_eq!(state.composer_image_count(), 0);
        fs::remove_file(&image).unwrap();
        fs::remove_file(&video).unwrap();
    }

    #[test]
    fn a_copied_draft_pastes_back_as_attachments_until_its_file_is_gone() {
        let dir = env::temp_dir().join(format!("dvz-clip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let image = dir.join("shot.png");
        fs::write(&image, b"\x89PNG\r\n\x1a\n").unwrap();
        let image_path = image.to_string_lossy().into_owned();
        let open = || {
            let mut state = starting_state();
            state.editor.set_history_log(dir.join("prompt-history.jsonl"), ".".to_owned());
            state
        };
        let mut source = open();
        source.handle_paste("첫 줄\n");
        source.attach_local_image(image_path.clone());
        source.handle_paste("설명");
        let copied = source.copy_composer_text(0..99).unwrap();
        assert_eq!(copied, format!("첫 줄\n{image_path} 설명"));

        let mut target = open();
        apply_terminal_paste(&mut target, &mut ComposerPasteBuffer::new(), &copied);
        assert_eq!(target.editor.display_text(), "첫 줄\n\u{fffc}설명");
        assert_eq!(target.view().composer_images, [image_path.as_str()]);

        // 첨부할 파일이 사라졌으면 경로가 든 글로 남긴다.
        fs::remove_file(&image).unwrap();
        let mut target = open();
        apply_terminal_paste(&mut target, &mut ComposerPasteBuffer::new(), &copied);
        assert_eq!(target.editor.text(), copied);
        assert_eq!(target.composer_image_count(), 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn pasted_image_text_attaches_without_entering_the_editor() {
        let path = std::env::temp_dir().join(format!(
            "devez-paste-burst-image-{}.png",
            std::process::id()
        ));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let mut state = starting_state();
        apply_composer_text(
            &mut state,
            BufferedText {
                text: path.to_string_lossy().into_owned(),
                pasted: true,
                target: BufferedTextTarget::Composer,
            },
        );

        assert!(state.editor.is_empty());
        assert_eq!(state.composer_image_count(), 1);
        std::fs::remove_file(path).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn attachment_path_accepts_a_delayed_final_keystroke_only_after_a_paste() {
        for extension in ["pNg", "mp4", "webp"] {
            let file = env::temp_dir().join(format!("dvz-split-end-{}.{extension}", std::process::id()));
            fs::write(&file, b"\x89PNG\r\n\x1a\n").unwrap();
            let path = format!("@{}", file.display());
            let (prefix, last) = path.split_at(path.len() - 1);
            for (delay, count) in [(220, 1), (3_000, 0)] {
                let mut state = starting_state();
                let mut buffer = ComposerPasteBuffer::new();
                let now = Instant::now();
                for ch in prefix.chars() {
                    buffer.observe(press(KeyCode::Char(ch), KeyModifiers::NONE), now);
                }
                assert!(flush_composer_paste(&mut state, &mut buffer, now + Duration::from_millis(130)));
                buffer.observe(
                    press(KeyCode::Char(last.chars().next().unwrap()), KeyModifiers::NONE),
                    now + Duration::from_millis(delay),
                );
                flush_composer_paste_now(&mut state, &mut buffer);
                assert_eq!(state.composer_image_count(), count, "{extension} {delay}");
                if count == 0 {
                    assert_eq!(state.editor.text(), path);
                }
            }
            fs::remove_file(file).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn an_image_path_pasted_in_pieces_still_attaches() {
        let path = std::env::temp_dir().join(format!(
            "devez-split-paste-image-{}.png",
            std::process::id()
        ));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let text = path.to_string_lossy().into_owned();
        let mut state = starting_state();
        state.handle_buffered_composer_text("note ", false);
        // Typed over a selection, the first key is flushed on its own; a slow
        // frame then splits the rest of the burst once more.
        let middle = text.char_indices().nth(text.chars().count() / 2).unwrap().0;
        for (piece, pasted) in [
            (&text[..1], false),
            (&text[1..middle], true),
            (&text[middle..], true),
        ] {
            apply_composer_text(
                &mut state,
                BufferedText {
                    text: piece.to_owned(),
                    pasted,
                    target: BufferedTextTarget::Composer,
                },
            );
        }

        assert_eq!(state.editor.text(), "note ");
        assert_eq!(state.composer_image_count(), 1);

        // A path typed by hand stays text even when a pasted space follows it.
        state.handle_buffered_composer_text(&text, false);
        apply_composer_text(
            &mut state,
            BufferedText {
                text: "  ".to_owned(),
                pasted: true,
                target: BufferedTextTarget::Composer,
            },
        );
        assert_eq!(state.editor.text(), format!("note {text}  "));
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn pasted_image_path_stays_in_the_focused_question_editor() {
        let path = std::env::temp_dir().join(format!(
            "devez-question-paste-image-{}.png",
            std::process::id()
        ));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [{ "label": "첫째", "description": "설명" }]
                }]
            }),
        );
        state.handle_key(press(KeyCode::Char('2'), KeyModifiers::NONE));

        apply_direct_paste(&mut state, &path.to_string_lossy());

        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text),
            Some(path.to_string_lossy().into_owned())
        );
        assert_eq!(state.composer_image_count(), 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn typed_image_path_stays_text_even_when_the_file_exists() {
        let path =
            std::env::temp_dir().join(format!("devez-typed-image-{}.png", std::process::id()));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\n").unwrap();
        let mut state = starting_state();
        let text = path.to_string_lossy().into_owned();

        apply_composer_text(
            &mut state,
            BufferedText {
                text: text.clone(),
                pasted: false,
                target: BufferedTextTarget::Composer,
            },
        );

        assert_eq!(state.editor.text(), text);
        assert_eq!(state.composer_image_count(), 0);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn buffered_typing_keeps_a_paste_block_collapsed_until_the_same_text_is_pasted_again() {
        let pasted = "one\ntwo\nthree\nfour\nfive\nsix";
        let mut state = starting_state();
        apply_composer_text(
            &mut state,
            BufferedText {
                text: pasted.to_owned(),
                pasted: true,
                target: BufferedTextTarget::Composer,
            },
        );

        apply_composer_text(
            &mut state,
            BufferedText {
                text: " ".to_owned(),
                pasted: false,
                target: BufferedTextTarget::Composer,
            },
        );
        assert_eq!(state.editor.paste_summary_lines(), Some(6));

        apply_composer_text(
            &mut state,
            BufferedText {
                text: pasted.to_owned(),
                pasted: true,
                target: BufferedTextTarget::Composer,
            },
        );
        assert_eq!(state.editor.paste_summary_lines(), None);
        assert_eq!(state.editor.text(), format!("{pasted} "));
    }

    #[test]
    fn raw_second_paste_expands_without_submitting_when_ctrl_v_is_not_forwarded() {
        let pasted = "\na\nb\nc\nd\ne";
        let mut state = starting_state();
        state.handle_paste(pasted);
        let mut buffer = ComposerPasteBuffer::new();
        let base = Instant::now();

        for (index, ch) in pasted.chars().enumerate() {
            let at = base + Duration::from_millis(index as u64 * 40);
            if index > 0 {
                assert!(!flush_composer_paste(
                    &mut state,
                    &mut buffer,
                    at - Duration::from_millis(20),
                ));
            }
            let code = if ch == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(ch)
            };
            let action = observe_key(&mut state, &mut buffer, press(code, KeyModifiers::NONE), at);
            assert!(!matches!(action, Action::Submit(_)));
        }

        assert_eq!(state.editor.paste_summary_lines(), None);
        assert_eq!(state.editor.text(), pasted);
    }

    #[test]
    fn an_ime_commit_waits_until_terminal_cleanup_before_repainting_an_inline_answer() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [
                        { "label": "첫째", "description": "설명" },
                        { "label": "둘째", "description": "설명" },
                        { "label": "셋째", "description": "설명" }
                    ]
                }]
            }),
        );
        state.handle_key(press(KeyCode::Char('4'), KeyModifiers::NONE));
        let mut buffer = ComposerPasteBuffer::new();

        let release = KeyEvent::new_with_kind(
            KeyCode::Char('ㅌ'),
            KeyModifiers::NONE,
            KeyEventKind::Release,
        );
        assert!(matches!(
            observe_key(&mut state, &mut buffer, release, Instant::now()),
            Action::Tick(false)
        ));
        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text)
                .as_deref(),
            Some("")
        );

        let committed_at = Instant::now();
        assert!(matches!(
            observe_key(
                &mut state,
                &mut buffer,
                press(KeyCode::Char('테'), KeyModifiers::NONE),
                committed_at,
            ),
            Action::None
        ));
        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text)
                .as_deref(),
            Some("")
        );
        assert!(buffer.is_buffering());
        assert!(!flush_composer_paste(
            &mut state,
            &mut buffer,
            committed_at + Duration::from_millis(1),
        ));
        assert!(flush_composer_paste(
            &mut state,
            &mut buffer,
            committed_at + Duration::from_millis(30),
        ));
        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text)
                .as_deref(),
            Some("테")
        );
    }

    #[test]
    fn enter_submits_a_hangul_answer_committed_in_the_same_terminal_batch() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [
                        { "label": "첫째", "description": "설명" },
                        { "label": "둘째", "description": "설명" },
                        { "label": "셋째", "description": "설명" }
                    ]
                }]
            }),
        );
        state.handle_key(press(KeyCode::Char('4'), KeyModifiers::NONE));
        let mut buffer = ComposerPasteBuffer::new();
        let committed_at = Instant::now();

        assert!(matches!(
            observe_key(
                &mut state,
                &mut buffer,
                press(KeyCode::Char('답'), KeyModifiers::NONE),
                committed_at,
            ),
            Action::None
        ));
        let action = observe_key(
            &mut state,
            &mut buffer,
            press(KeyCode::Enter, KeyModifiers::NONE),
            committed_at,
        );

        assert!(matches!(
            action,
            Action::RpcResponse { ref result, .. } if result.to_string().contains("답")
        ));
        let committed = state.drain_committed();
        assert_eq!(
            committed.last().map(|block| block.body.as_str()),
            Some("어느 것인가요:\n  ↳ 답")
        );
    }

    #[test]
    fn reaching_other_by_arrow_accepts_text_without_an_activation_enter() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [
                        { "label": "첫째", "description": "설명" },
                        { "label": "둘째", "description": "설명" },
                        { "label": "셋째", "description": "설명" }
                    ]
                }]
            }),
        );
        for _ in 0..3 {
            state.handle_key(press(KeyCode::Down, KeyModifiers::NONE));
        }
        let mut buffer = ComposerPasteBuffer::new();
        let committed_at = Instant::now();

        observe_key(
            &mut state,
            &mut buffer,
            press(KeyCode::Char('답'), KeyModifiers::NONE),
            committed_at,
        );
        assert!(flush_composer_paste(
            &mut state,
            &mut buffer,
            committed_at + Duration::from_millis(30),
        ));

        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text)
                .as_deref(),
            Some("답")
        );
    }

    #[test]
    fn choosing_number_four_focuses_only_its_inline_editor_and_enter_submits_it() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [
                        { "label": "첫째", "description": "설명" },
                        { "label": "둘째", "description": "설명" },
                        { "label": "셋째", "description": "설명" }
                    ]
                }]
            }),
        );
        let mut buffer = ComposerPasteBuffer::new();
        let selected_at = Instant::now();

        assert!(matches!(
            observe_key(
                &mut state,
                &mut buffer,
                press(KeyCode::Char('4'), KeyModifiers::NONE),
                selected_at,
            ),
            Action::None
        ));
        observe_key(
            &mut state,
            &mut buffer,
            press(KeyCode::Char('답'), KeyModifiers::NONE),
            selected_at + Duration::from_millis(1),
        );
        assert!(flush_composer_paste(
            &mut state,
            &mut buffer,
            selected_at + Duration::from_millis(30),
        ));
        let overlay = state.view().overlay.expect("question overlay");
        assert_eq!(overlay.input.map(Editor::text).as_deref(), Some("답"));
        assert_eq!(overlay.lines[4].text, "답");
        assert!(overlay.lines[4].selected);

        assert!(matches!(
            observe_key(
                &mut state,
                &mut buffer,
                press(KeyCode::Enter, KeyModifiers::NONE),
                selected_at + Duration::from_millis(31),
            ),
            Action::RpcResponse { .. }
        ));
        assert!(state.editor.is_empty());
    }

    #[test]
    fn buffered_question_text_never_leaks_into_the_main_composer() {
        let mut state = starting_state();
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": [{ "label": "첫째", "description": "설명" }]
                }]
            }),
        );
        state.handle_key(press(KeyCode::Char('2'), KeyModifiers::NONE));
        let mut buffer = ComposerPasteBuffer::new();
        let committed_at = Instant::now();
        observe_key(
            &mut state,
            &mut buffer,
            press(KeyCode::Char('직'), KeyModifiers::NONE),
            committed_at,
        );

        let action = state.click_overlay_row(1);
        assert!(matches!(action, Action::RpcResponse { .. }));
        assert!(flush_composer_paste(
            &mut state,
            &mut buffer,
            committed_at + Duration::from_millis(30),
        ));
        assert!(state.editor.is_empty());
    }

    #[test]
    fn buffered_composer_text_keeps_its_owner_when_a_question_opens() {
        let mut state = starting_state();
        let mut buffer = ComposerPasteBuffer::new();
        let typed_at = Instant::now();
        observe_key(
            &mut state,
            &mut buffer,
            press(KeyCode::Char('초'), KeyModifiers::NONE),
            typed_at,
        );
        state.begin_server_request(
            json!(1),
            "item/tool/requestUserInput",
            &json!({
                "questions": [{
                    "id": "q1",
                    "question": "어느 것인가요?",
                    "options": []
                }]
            }),
        );

        assert!(flush_composer_paste(
            &mut state,
            &mut buffer,
            typed_at + Duration::from_millis(30),
        ));

        assert_eq!(state.editor.text(), "초");
        assert_eq!(
            state
                .view()
                .overlay
                .and_then(|overlay| overlay.input)
                .map(Editor::text)
                .as_deref(),
            Some("")
        );
    }

    /// A Windows clipboard holds CRLF, while the keys the terminal synthesizes
    /// for the same payload carry one Enter per line. The second paste still has
    /// to read as the block already collapsed — and its trailing line ending
    /// must not reach the composer as a submit key.
    #[test]
    fn a_crlf_second_paste_expands_the_block_instead_of_submitting() {
        let pasted = "a\r\nb\r\nc\r\nd\r\ne\r\nf";
        let mut state = starting_state();
        state.handle_paste(pasted);
        assert_eq!(state.editor.paste_summary_lines(), Some(6));
        let mut buffer = ComposerPasteBuffer::new();
        let base = Instant::now();

        let mut at = base;
        for ch in pasted.chars().filter(|&ch| ch != '\r').chain(['\n']) {
            at += Duration::from_millis(1);
            let code = if ch == '\n' {
                KeyCode::Enter
            } else {
                KeyCode::Char(ch)
            };
            let action = observe_key(&mut state, &mut buffer, press(code, KeyModifiers::NONE), at);
            assert!(!matches!(action, Action::Submit(_)), "no key may submit");
        }

        assert_eq!(
            state.editor.paste_summary_lines(),
            None,
            "the block expanded"
        );
        // The buffer keeps the paste with its line endings normalized to LF.
        assert!(state.editor.text().starts_with(&pasted.replace("\r\n", "\n")));
    }

    /// The model and effort readings stand for the commands that change them, so a
    /// click opens the very picker `/model` and `/effort` open.
    #[test]
    fn clicking_the_status_readings_opens_the_matching_picker() {
        let mut state = state_with_a_model();

        pick_action(&mut state, Pick::Model);
        assert!(state.view().overlay.is_some(), "the model picker is open");

        let mut state = state_with_a_model();
        pick_action(&mut state, Pick::EffortSetting);
        assert!(state.view().overlay.is_some(), "the effort picker is open");
    }

    #[test]
    fn buffered_space_toggles_the_selected_statusline_field() {
        let mut state = state_with_a_model();
        state.editor.set_text("/statusline");
        state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));

        let action = observe_key(
            &mut state,
            &mut ComposerPasteBuffer::new(),
            press(KeyCode::Char(' '), KeyModifiers::NONE),
            Instant::now(),
        );

        assert!(matches!(
            action,
            Action::PersistStatusLine {
                key_path: "status_line_model",
                enabled: false,
            }
        ));

        assert_eq!(
            state.view().overlay.expect("status line picker").lines[0].text,
            format!("{} Model", crate::state::UNCHECKED_BOX)
        );
    }

    /// An open picker is no reason to make the other reading dead: clicking it
    /// switches straight over, which is how one gets from `/model` to `/effort`
    /// without touching the keyboard.
    #[test]
    fn the_readings_switch_between_the_two_open_pickers() {
        let mut state = state_with_a_model();

        pick_action(&mut state, Pick::Model);
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Model".to_owned())
        );

        pick_action(&mut state, Pick::EffortSetting);
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Effort".to_owned())
        );

        pick_action(&mut state, Pick::Model);
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Model".to_owned())
        );
    }

    /// Clicking a model row does what typing its number does: takes the model and
    /// moves on to its effort, then how long the pick should last.
    #[test]
    fn clicking_a_model_row_carries_on_to_the_scope_question() {
        let mut state = state_with_a_model();
        pick_action(&mut state, Pick::Model);

        pick_action(&mut state, Pick::Row(0));
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Effort".to_owned())
        );

        pick_action(&mut state, Pick::Effort(0));
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Apply to".to_owned())
        );

        // The summary and the blank above the choices are not choices.
        pick_action(&mut state, Pick::Row(0));
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Apply to".to_owned())
        );

        // The first choice sits under those two rows, and applies the pick.
        pick_action(&mut state, Pick::Row(2));
        assert!(state.view().overlay.is_none(), "the pick was applied");
    }

    /// The track beside the model list is a control, so a click only moves it. The
    /// effort picker has nothing else to answer for, so a click there settles it.
    #[test]
    fn clicking_an_effort_step_adjusts_in_one_picker_and_applies_in_the_other() {
        let mut state = state_with_a_model();
        pick_action(&mut state, Pick::Model);

        pick_action(&mut state, Pick::Effort(0));
        assert_eq!(
            state.view().overlay.map(|overlay| overlay.title),
            Some("Model".to_owned()),
            "the model picker stays open"
        );

        let mut state = state_with_a_model();
        pick_action(&mut state, Pick::EffortSetting);
        pick_action(&mut state, Pick::Effort(0));

        assert!(state.view().overlay.is_none(), "the effort picker closed");
        assert!(
            state
                .view()
                .status_line
                .is_some_and(|status| status.effort.as_deref() == Some("low"))
        );
    }

    /// Every panel that paints the mark answers for it, and nothing else does.
    #[test]
    fn the_mark_closes_the_pickers_that_paint_it() {
        for pick in [Pick::Model, Pick::EffortSetting] {
            let mut state = state_with_a_model();
            pick_action(&mut state, pick);
            let overlay = state.view().overlay.expect("a picker is open");
            assert!(overlay.closable, "it paints the mark");

            pick_action(&mut state, Pick::Close);

            assert!(state.view().overlay.is_none(), "the mark closed it");
        }

        // The `Apply to` step is the same flow, so it closes the same way.
        let mut state = state_with_a_model();
        pick_action(&mut state, Pick::Model);
        pick_action(&mut state, Pick::Row(0));
        assert!(state.view().overlay.is_some_and(|overlay| overlay.closable));
        pick_action(&mut state, Pick::Close);
        assert!(state.view().overlay.is_none());
    }

    /// With nothing open the mark is not painted anywhere, so a click that claims
    /// to be on it changes nothing.
    #[test]
    fn closing_with_nothing_open_does_nothing() {
        let mut state = starting_state();

        assert!(matches!(
            pick_action(&mut state, Pick::Close),
            Action::Tick(false)
        ));
    }

    /// With nothing open there is no overlay to answer for a row click.
    #[test]
    fn overlay_picks_do_nothing_with_no_overlay_open() {
        let mut state = starting_state();

        assert!(matches!(
            pick_action(&mut state, Pick::Row(3)),
            Action::Tick(false)
        ));
        assert!(matches!(
            pick_action(&mut state, Pick::Effort(1)),
            Action::Tick(false)
        ));
    }

    #[test]
    fn side_exit_key_guard_absorbs_repeats_until_the_key_settles() {
        let base = Instant::now();
        let mut guard = Some(base + SIDE_EXIT_KEY_SETTLE);
        let ctrl_c = press(KeyCode::Char('c'), KeyModifiers::CONTROL);
        let ordinary = press(KeyCode::Char('x'), KeyModifiers::NONE);

        assert!(suppress_side_exit_key(
            &mut guard,
            &ctrl_c,
            base + Duration::from_millis(200)
        ));
        assert!(suppress_side_exit_key(
            &mut guard,
            &ctrl_c,
            base + Duration::from_millis(400)
        ));
        assert!(!suppress_side_exit_key(
            &mut guard,
            &ordinary,
            base + Duration::from_millis(410)
        ));
        assert!(!suppress_side_exit_key(
            &mut guard,
            &ctrl_c,
            base + Duration::from_millis(700)
        ));
        assert_eq!(guard, None);
    }

    /// Only a bare Esc press cancels a send. Anything the event loop gives another
    /// meaning to has to reach it untouched.
    #[test]
    fn only_a_bare_escape_press_cancels_a_waiting_send() {
        use crossterm::event::{KeyEventKind, KeyEventState};

        let escape = |modifiers, kind| KeyEvent {
            code: KeyCode::Esc,
            modifiers,
            kind,
            state: KeyEventState::NONE,
        };

        assert!(is_wait_interrupt_key(&escape(
            KeyModifiers::NONE,
            KeyEventKind::Press
        )));
        assert!(!is_wait_interrupt_key(&escape(
            KeyModifiers::NONE,
            KeyEventKind::Release
        )));
        assert!(!is_wait_interrupt_key(&escape(
            KeyModifiers::SHIFT,
            KeyEventKind::Press
        )));
        assert!(!is_wait_interrupt_key(&KeyEvent {
            code: KeyCode::Char('c'),
            modifiers: KeyModifiers::CONTROL,
            kind: KeyEventKind::Press,
            state: KeyEventState::NONE,
        }));
    }

    #[tokio::test]
    async fn a_wait_holds_other_input_once_and_still_sees_escape() {
        use crossterm::event::{KeyEventKind, KeyEventState};

        let key = |code, kind| {
            Ok(Event::Key(KeyEvent {
                code,
                modifiers: KeyModifiers::NONE,
                kind,
                state: KeyEventState::NONE,
            }))
        };
        input_hub::defer(key(KeyCode::Enter, KeyEventKind::Release));
        input_hub::defer(key(KeyCode::Esc, KeyEventKind::Press));
        let stop = std::sync::Arc::new(tokio::sync::Notify::new());
        let waiting = std::sync::Arc::clone(&stop);
        let result = timeout(
            Duration::from_secs(2),
            await_deferring_input(
                async move { waiting.notified().await },
                Duration::from_millis(50),
                |wake| match wake {
                    Wake::Input(Ok(Event::Key(pressed))) if is_wait_interrupt_key(&pressed) => {
                        stop.notify_one();
                        Ok(None)
                    }
                    Wake::Input(event) => Ok(Some(event)),
                    Wake::Tick => Ok(None),
                },
            ),
        )
        .await
        .expect("the Esc behind another key reached the wait");
        assert!(result.is_ok());
        input_hub::defer_front(key(KeyCode::Enter, KeyEventKind::Press));
        assert!(matches!(
            input_hub::deferred_event(),
            Some(Ok(Event::Key(KeyEvent { code: KeyCode::Enter, kind: KeyEventKind::Press, .. })))
        ));
        assert!(matches!(
            input_hub::deferred_event(),
            Some(Ok(Event::Key(KeyEvent { code: KeyCode::Enter, kind: KeyEventKind::Release, .. })))
        ));
        assert!(input_hub::deferred_event().is_none());
    }

    #[tokio::test]
    async fn a_slow_start_request_keeps_advancing_its_paint_clock() {
        use std::sync::{
            Arc,
            atomic::{AtomicUsize, Ordering},
        };

        let ticks = Arc::new(AtomicUsize::new(0));
        let wake = Arc::new(tokio::sync::Notify::new());
        let waiting_ticks = Arc::clone(&ticks);
        let waiting_wake = Arc::clone(&wake);
        let response = timeout(
            Duration::from_secs(1),
            await_with_ticks(
                async move {
                    while waiting_ticks.load(Ordering::SeqCst) < 3 {
                        waiting_wake.notified().await;
                    }
                    "ready"
                },
                Duration::from_millis(2),
                // The terminal belongs to the test harness here, so the wait
                // watches its clock alone.
                false,
                |_| {
                    ticks.fetch_add(1, Ordering::SeqCst);
                    wake.notify_one();
                    Ok(())
                },
            ),
        )
        .await
        .expect("the paint clock did not advance")
        .unwrap();

        assert_eq!(response, "ready");
        assert!(
            ticks.load(Ordering::SeqCst) >= 3,
            "the wait kept repainting before the reply"
        );
    }

    /// A prompt sent before `thread/start` answers must not be dropped: it is held
    /// and replayed, so the head start the painted screen buys is real.
    #[test]
    fn a_prompt_submitted_during_startup_is_queued_not_lost() {
        let mut state = starting_state();
        let mut queued = None;
        assert!(state.thread_pending());

        state.handle_paste("hello");
        let action = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));

        assert!(hold_until_thread(&mut state, action, &mut queued).is_none());
        assert_eq!(queued.as_deref(), Some("hello"));
        assert!(state.busy, "the composer already showed the prompt as sent");
        // The wait itself is silent, but a prompt sent into it is not: the user gets
        // the same `Working` line they would for any other turn.
        assert!(
            state
                .view()
                .activity
                .as_deref()
                .is_some_and(|activity| activity.contains("Working.. (")),
            "a queued prompt still reports as working"
        );
    }

    /// The second Enter cannot steer a turn that has not started, so it joins the
    /// queued prompt instead of erroring against an empty thread id.
    #[test]
    fn a_second_prompt_during_startup_joins_the_queued_one() {
        let mut state = starting_state();
        let mut queued = None;

        for prompt in ["first", "second"] {
            state.handle_paste(prompt);
            let action = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
            hold_until_thread(&mut state, action, &mut queued);
        }

        assert_eq!(queued.as_deref(), Some("first\n\nsecond"));
    }

    #[test]
    fn attachment_startup_keeps_each_input_separate_from_the_next_draft() {
        for cancel in [false, true] {
            let mut state = starting_state();
            let mut queued = None;
            for (text, file) in [("첫째", "first.png"), ("둘째", "second.mp4")] {
                state.handle_paste(text);
                state.attach_local_image(file.to_owned());
                let action = state.handle_key(KeyEvent::from(KeyCode::Enter));
                hold_until_thread(&mut state, action, &mut queued);
                assert_eq!(state.composer_image_count(), 0);
            }
            if cancel {
                let action = state.handle_key(KeyEvent::from(KeyCode::Esc));
                hold_until_thread(&mut state, action, &mut queued);
                assert!(queued.is_none());
                assert_eq!(state.editor.display_text(), "첫째\u{fffc}\n\n둘째\u{fffc}");
                assert_eq!(state.view().composer_images, ["first.png", "second.mp4"]);
            } else {
                state.attach_local_image("draft.png".into());
                state.attach_thread("thread".into(), ".".into(), "gpt-5.6-sol", None);
                let input = state.turn_input(queued.unwrap());
                assert_eq!(input.len(), 3);
                assert_eq!(input[0]["text"], "첫째\n\n둘째");
                assert_eq!(input[1]["path"], "first.png");
                assert_eq!(input[2]["text"], "second.mp4");
                assert_eq!(state.view().composer_images, ["draft.png"]);
            }
        }
    }

    /// Ctrl+C over a queued prompt reads like interrupting a live turn.
    #[test]
    fn interrupting_startup_drops_the_queued_prompt() {
        let mut state = starting_state();
        let mut queued = None;
        state.handle_paste("hello");
        let submit = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
        hold_until_thread(&mut state, submit, &mut queued);

        let interrupt = state.handle_key(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
        assert!(hold_until_thread(&mut state, interrupt, &mut queued).is_none());

        assert_eq!(queued, None);
        assert!(!state.busy);
        assert!(
            state
                .drain_committed()
                .iter()
                .all(|block| !matches!(block.kind, BlockKind::User))
        );
        assert_eq!(state.take_discarded_prompt_ids().len(), 1);
        // The first Ctrl+C interrupts and arms the quit, so its notice takes the
        // activity slot ahead of the interrupted label.
        assert!(
            state
                .view()
                .activity
                .is_some_and(|activity| activity.contains("Ctrl+C"))
        );
    }

    /// Local UI work stays available during the wait; thread-bound work is not sent
    /// against a session that does not exist yet.
    #[test]
    fn startup_allows_local_actions_and_defers_thread_bound_ones() {
        let mut state = starting_state();
        let mut queued = None;

        assert!(
            hold_until_thread(
                &mut state,
                Action::SetTheme(theme::ThemeKind::Soft),
                &mut queued
            )
            .is_some()
        );
        assert!(hold_until_thread(&mut state, Action::Quit, &mut queued).is_some());
        assert!(
            hold_until_thread(
                &mut state,
                Action::RunShell("Get-Location".to_owned()),
                &mut queued
            )
            .is_some()
        );
        assert!(hold_until_thread(&mut state, Action::Compact, &mut queued).is_none());
    }

    #[test]
    fn startup_keeps_composer_setting_clicks_until_the_thread_is_bound() {
        let mut state = starting_state();
        let mut queued = None;

        let (shell, diff) = state.cycle_vibe_mode();
        let vibe = Action::PersistVibeDisplayModes {
            vibe: state.vibe_mode(),
            response: state.response_length(),
            shell,
            diff,
        };
        assert!(hold_until_thread(&mut state, vibe, &mut queued).is_none());
        assert!(hold_until_thread(&mut state, Action::SetFast(true), &mut queued).is_none());

        let deferred = state.take_deferred_startup_actions();
        assert_eq!(deferred.len(), 2);
        assert!(
            deferred
                .iter()
                .any(|action| matches!(action, Action::PersistVibeDisplayModes { .. }))
        );
        assert!(
            deferred
                .iter()
                .any(|action| matches!(action, Action::SetFast(true)))
        );
    }

    /// The resume picker reads `thread/list`, not the thread being started, so
    /// `/resume` right after launch opens it instead of asking the user to retry.
    #[test]
    fn resume_opens_the_picker_while_the_session_is_still_starting() {
        let mut state = starting_state();
        let mut queued = None;

        let held = hold_until_thread(&mut state, Action::OpenResume, &mut queued);

        assert!(
            matches!(held, Some(Action::OpenResume)),
            "the picker request is passed through to be listed"
        );
        assert!(
            state.drain_committed().is_empty(),
            "no `session not ready` notice is raised"
        );
    }

    #[test]
    fn resume_list_uses_the_selected_provider() {
        assert_eq!(session_provider("gpt-5.6-sol"), "codex");
        assert_eq!(session_provider("claude:opus[1m]"), "claude");
        assert_eq!(session_provider("opencode:opencode/big-pickle"), "opencode");
    }

    /// Picking a session mid-wait cannot run `thread/resume` yet — the thread being
    /// started is not there to switch away from — so it is held and replayed by the
    /// event loop the moment the session binds.
    #[test]
    fn a_session_picked_during_startup_is_resumed_once_the_thread_lands() {
        let mut state = starting_state();
        let mut queued = None;

        let held = hold_until_thread(
            &mut state,
            Action::ResumeThread("thread-9".to_owned()),
            &mut queued,
        );

        assert!(held.is_none(), "the switch waits for the session");
        assert!(state.drain_committed().is_empty(), "the wait is silent");

        let deferred = state.take_deferred_resume().expect("the switch is owed");
        assert_eq!(deferred.target, "thread-9");
        assert!(
            !state.has_deferred_resume(),
            "the held switch runs exactly once"
        );
    }

    /// A prompt typed after a session was picked must not start a turn on the session
    /// being left: `prepare_resume` forgets the turn id without interrupting it, so
    /// that turn would run on server-side with nothing watching it. It rides along.
    #[test]
    fn a_prompt_typed_after_picking_a_session_travels_with_the_switch() {
        let mut state = starting_state();
        let mut queued = None;
        hold_until_thread(
            &mut state,
            Action::ResumeThread("thread-9".to_owned()),
            &mut queued,
        );

        for prompt in ["first", "second"] {
            state.handle_paste(prompt);
            state.attach_local_image(format!("{prompt}.png"));
            let action = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
            hold_until_thread(&mut state, action, &mut queued);
        }

        assert_eq!(
            queued, None,
            "the session being started is never given the prompt"
        );
        let deferred = state.take_deferred_resume().expect("the switch is owed");
        assert_eq!(deferred.target, "thread-9");
        state.prepare_resume();
        state.attach_thread(deferred.target, ".".into(), "gpt-5.6-sol", None);
        state.attach_local_image("draft.png".into());
        let text = state.start_deferred_prompts(deferred.prompts).unwrap();
        assert_eq!(text, "first\n\nsecond");
        let input = state.turn_input(text);
        assert_eq!(input[1]["path"], "first.png");
        assert_eq!(input[2]["path"], "second.png");
        assert_eq!(state.view().composer_images, ["draft.png"]);
        state.handle_key(press(KeyCode::Char('s'), KeyModifiers::CONTROL));
        assert!(state.restore_unsent_steer());
        assert_eq!(state.editor.display_text(), "first\u{fffc}\n\nsecond\u{fffc}");
        assert_eq!(state.view().composer_images, ["first.png", "second.png"]);
    }

    /// Choosing again before the session lands only changes where the prompt goes.
    #[test]
    fn repicking_a_session_keeps_the_prompt_typed_for_the_switch() {
        let mut state = starting_state();
        let mut queued = None;
        hold_until_thread(
            &mut state,
            Action::ResumeThread("thread-9".to_owned()),
            &mut queued,
        );
        state.handle_paste("hello");
        let submit = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
        hold_until_thread(&mut state, submit, &mut queued);

        hold_until_thread(
            &mut state,
            Action::ResumeThread("thread-4".to_owned()),
            &mut queued,
        );

        let deferred = state.take_deferred_resume().expect("the switch is owed");
        assert_eq!(deferred.target, "thread-4", "the newest pick wins");
        assert_eq!(deferred.prompts[0].as_str(), "hello");
    }

    /// Ctrl+C takes back the prompt. The switch is a separate request and stands.
    #[test]
    fn interrupting_a_deferred_prompt_leaves_the_switch_owed() {
        let mut state = starting_state();
        let mut queued = None;
        hold_until_thread(
            &mut state,
            Action::ResumeThread("thread-9".to_owned()),
            &mut queued,
        );
        state.handle_paste("hello");
        let submit = state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));
        hold_until_thread(&mut state, submit, &mut queued);

        let interrupt = state.handle_key(press(KeyCode::Char('c'), KeyModifiers::CONTROL));
        hold_until_thread(&mut state, interrupt, &mut queued);

        assert!(!state.busy);
        let deferred = state
            .take_deferred_resume()
            .expect("the switch still stands");
        assert_eq!(deferred.target, "thread-9");
        assert!(deferred.prompts.is_empty(), "the prompt was taken back");
        assert_eq!(state.editor.text(), "hello");
    }

    /// `/new` wipes first and loads after: the old transcript is gone and the fresh
    /// welcome panel is up with the spinner, rather than the previous conversation
    /// sitting frozen on screen for the length of `thread/start`.
    #[test]
    fn new_thread_clears_the_screen_before_the_wait_begins() {
        let mut state = starting_state();
        state.attach_thread("thread-1".to_owned(), ".".to_owned(), "gpt-5.6-sol", None);
        state.handle_paste("old prompt");
        state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));

        state.prepare_new_thread();
        state.begin_thread_switch();

        assert!(
            state.thread_pending(),
            "the wait renders as a pending session"
        );
        assert!(!state.busy, "the previous turn does not carry over");
        assert!(state.editor.is_empty());
        assert!(state.drain_committed().is_empty(), "transcript was wiped");

        let view = state.view();
        assert!(
            view.welcome.is_some(),
            "the fresh welcome panel is already up"
        );
        assert!(view.status_line.is_some(), "the status line stays painted");
        assert_eq!(
            view.activity, None,
            "the wait is silent: the screen just reads as ready"
        );
    }

    /// `/resume` keeps the previous transcript painted and names the wait until
    /// the replacement history is ready for one final screen swap.
    #[test]
    fn resume_wait_shows_a_loading_state_before_history_arrives() {
        let mut state = starting_state();
        state.attach_thread("thread-1".to_owned(), ".".to_owned(), "gpt-5.6-sol", None);
        state.handle_paste("old prompt");
        state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));

        state.prepare_resume();
        state.begin_thread_switch();
        state.set_host_loading(true);

        assert!(state.thread_pending());
        assert!(!state.busy);
        assert!(state.drain_committed().is_empty(), "transcript was wiped");

        let view = state.view();
        assert!(view.welcome.is_none());
        assert!(view.status_line.is_some(), "the status line stays painted");
        assert_eq!(view.activity.as_deref(), Some("Loading session"));
    }

    /// A failed switch must not strand the UI pending against a thread that will
    /// never arrive — the session goes back to the one it left.
    /// 카드가 열려 있을 때의 스크롤 키는 카드가 받고, 잘린 글이 없으면 카드의 답으로 간다.
    #[test]
    fn page_keys_reach_the_text_cut_off_inside_an_open_card() {
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        renderer.set_terminal_size((100, 40));
        let mut state = AppState::new(
            "thread-1".to_owned(), ".".to_owned(), "시험".to_owned(), Vec::new(), "gpt-5.6-sol", None,
        );
        let steps = (1..=40).map(|step| format!("step-{step}")).collect::<Vec<_>>().join("\n");
        state.handle_notification("error", &json!({ "turnId": "turn-1", "willRetry": false, "error": {
            "message": "stopped", "codexErrorInfo": "misalignmentPolicyViolation",
            "misalignment": { "detailedExplanation": steps, "steer": { "message": "go on" } }
        } }));
        let mut buffer = ComposerPasteBuffer::default();
        let mut key = |state: &mut AppState, renderer: &mut Renderer, code| {
            renderer.render(&[], state.view()).unwrap();
            observe_composer_key_with_scroll(state, renderer, &mut buffer, press(code, KeyModifiers::NONE), Instant::now())
        };
        assert!(matches!(key(&mut state, &mut renderer, KeyCode::PageDown), Action::None));
        key(&mut state, &mut renderer, KeyCode::Enter);
        assert!(matches!(key(&mut state, &mut renderer, KeyCode::PageUp), Action::Tick(false)));
        assert!(matches!(key(&mut state, &mut renderer, KeyCode::PageDown), Action::Tick(true)));
        assert!(matches!(key(&mut state, &mut renderer, KeyCode::PageUp), Action::Tick(true)));
        assert!(matches!(key(&mut state, &mut renderer, KeyCode::Enter), Action::ContinueStoppedChat(text) if text == "go on"));
    }

    #[test]
    fn continuing_a_stopped_chat_sends_the_message_verbatim_as_acknowledged() {
        let mut state = AppState::new(
            "thread-1".to_owned(), ".".to_owned(), "시험".to_owned(), Vec::new(), "gpt-5.6-sol", Some("high"),
        );
        let steer = "/new $skill @file 그대로";
        let params = continue_stopped_params(&mut state, steer, 1234);
        assert_eq!(params["threadId"], "thread-1");
        assert_eq!(params["input"], json!([{ "type": "text", "text": steer, "text_elements": [] }]));
        // 서버는 문자열 값만 받으므로 순정처럼 JSON을 글자로 담는다.
        assert_eq!(params["responsesapiClientMetadata"], json!({ "misalignment_override": "{\"timestamp\":1234}" }));
        // 빼면 대화에 이미 실린 지침이 유지되고, 보내면 확인한 메시지에 다른 글이 붙는다.
        assert!(params.get("additionalContext").is_none());
        assert_eq!(params["effort"], "high");
        assert_eq!(params["model"], state.selected_model_name());
    }

    #[test]
    fn a_failed_switch_falls_back_to_the_previous_thread() {
        let mut state = starting_state();
        state.attach_thread("thread-1".to_owned(), ".".to_owned(), "gpt-5.6-sol", None);
        let previous = state.thread_id.clone();

        state.prepare_resume();
        state.begin_thread_switch();
        assert!(state.thread_pending());

        abandon_thread_switch(&mut state, previous, "thread/resume 실패");

        assert!(!state.thread_pending());
        assert_eq!(state.thread_id, "thread-1");
        assert!(!state.busy);
        assert_eq!(state.view().activity, None, "the spinner stops");
    }

    #[test]
    fn a_request_from_a_session_off_screen_is_declined_by_kind() {
        assert!(same_thread("claude:abc", "abc"));
        assert!(!same_thread("claude:abc", "claude:xyz"));
        let id = json!({ "backend": "claude", "id": "h1" });

        let Action::RpcResponse { result, .. } =
            declined_foreign_request(id.clone(), "item/tool/requestUserInput")
        else {
            panic!("질문은 취소 응답이어야 한다");
        };
        assert_eq!(result, json!({ "answers": {}, "cancelled": true }));
        for method in [
            "item/commandExecution/requestApproval",
            "item/fileChange/requestApproval",
            "item/permissions/requestApproval",
        ] {
            let Action::RpcResponse { result, .. } = declined_foreign_request(id.clone(), method)
            else {
                panic!("권한 요청은 거절 응답이어야 한다");
            };
            assert_eq!(result, json!({ "decision": "decline" }));
        }
        assert!(matches!(declined_foreign_request(id, "x/y"), Action::RpcError { .. }));
    }

    #[test]
    fn a_resume_response_missing_its_thread_is_rejected() {
        assert!(parse_resumed_thread(&json!({ "cwd": ".", "model": "m" })).is_err());
        assert!(parse_resumed_thread(&json!({ "thread": { "id": "t" }, "model": "m" })).is_err());

        let resumed = parse_resumed_thread(&json!({
            "thread": { "id": "thread-9", "turns": [] },
            "cwd": "/repo",
            "model": "gpt-5.6-sol",
            "reasoningEffort": "xhigh"
        }))
        .expect("a complete response");

        assert_eq!(resumed.id, "thread-9");
        assert_eq!(resumed.cwd, "/repo");
        assert_eq!(resumed.model, "gpt-5.6-sol");
        assert_eq!(resumed.effort.as_deref(), Some("xhigh"));
    }

    #[test]
    fn resume_initial_turns_page_is_loaded_as_thread_history() {
        let thread = thread_with_initial_turns(&mut json!({
            "thread": { "id": "thread-9" },
            "initialTurnsPage": { "data": [{ "id": "turn-1", "items": [] }] }
        }))
        .expect("resume response");

        assert_eq!(
            thread.pointer("/turns/0/id").and_then(Value::as_str),
            Some("turn-1")
        );
    }

    #[test]
    fn resume_history_pages_request_full_items_in_chronological_order() {
        let params = turns_list_params("thread-9", Some("cursor-100"));

        assert_eq!(
            params.pointer("/threadId").and_then(Value::as_str),
            Some("thread-9")
        );
        assert_eq!(
            params.pointer("/cursor").and_then(Value::as_str),
            Some("cursor-100")
        );
        assert_eq!(
            params.pointer("/sortDirection").and_then(Value::as_str),
            Some("asc")
        );
        assert_eq!(
            params.pointer("/itemsView").and_then(Value::as_str),
            Some("full")
        );

        let first_page = turns_list_params("thread-9", None);
        assert!(first_page.get("cursor").is_none());
    }

    /// Once the new session lands the loading state has to clear itself, or the
    /// spinner would outlive the wait.
    #[test]
    fn attaching_a_new_thread_clears_the_loading_state() {
        let mut state = starting_state();
        state.prepare_new_thread();
        state.begin_thread_switch();

        state.attach_thread("thread-2".to_owned(), ".".to_owned(), "gpt-5.6-sol", None);

        assert!(!state.thread_pending());
        assert_eq!(state.view().activity, None);
    }

    /// The session id is the only thing missing from the first frame, so binding it
    /// must not disturb what is already on screen.
    #[test]
    fn attaching_the_thread_keeps_the_queued_prompt_on_screen() {
        let mut state = starting_state();
        state.handle_paste("hello");
        state.handle_key(press(KeyCode::Enter, KeyModifiers::NONE));

        state.attach_thread(
            "thread-1".to_owned(),
            ".".to_owned(),
            "gpt-5.6-sol",
            Some("high"),
        );

        assert!(!state.thread_pending());
        assert_eq!(state.thread_id, "thread-1");
        assert!(state.busy, "the queued prompt still has to start its turn");
    }

    /// The shapes here are the real `marketplace/upgrade` replies observed from
    /// codex 0.145: the scope always comes back in `selectedMarketplaces`, even
    /// when nothing needed refreshing.
    #[test]
    fn upgrade_results_report_the_scope_the_server_actually_used() {
        let untouched = json!({
            "selectedMarketplaces": ["example-marketplace"],
            "upgradedRoots": [],
            "errors": []
        });
        assert_eq!(
            format_upgrade_result(&untouched),
            "example-marketplace · 이미 최신 상태입니다."
        );

        let upgraded = json!({
            "selectedMarketplaces": ["a", "b"],
            "upgradedRoots": ["C:/a"],
            "errors": []
        });
        assert_eq!(
            format_upgrade_result(&upgraded),
            "a, b · 1개를 갱신했습니다."
        );

        let failed = json!({
            "selectedMarketplaces": ["a"],
            "upgradedRoots": [],
            "errors": [{ "message": "fetch failed" }]
        });
        assert_eq!(
            format_upgrade_result(&failed),
            "a · 0개 갱신 · 실패: fetch failed"
        );

        // A reply that names no scope must not claim one.
        assert_eq!(
            format_upgrade_result(&json!({})),
            "Git 마켓플레이스 · 이미 최신 상태입니다."
        );

        assert_eq!(
            format_upgrade_result(&json!({ "message": "Claude marketplace updated" })),
            "Claude marketplace updated"
        );
        // Real Claude CLI output: progress lines, then the outcome.
        assert_eq!(
            format_upgrade_result(&json!({
                "message": "Updating marketplace: seecode...Refreshing marketplace cache (timeout: 120s)…\n\
                            Clone complete, validating marketplace…\n\
                            ✔ Successfully updated marketplace: seecode\n"
            })),
            "✔ Successfully updated marketplace: seecode"
        );
    }

    #[test]
    fn reload_reports_stay_silent_unless_something_needs_attention() {
        // A clean reload prints only its title.
        let healthy = vec![McpServerInfo::probe("chrome", "unsupported", 3)];
        assert_eq!(format_reload_report(None, None, Some(&healthy)), "");
        assert_eq!(format_reload_report(None, None, None), "");

        // Anything left unusable is still named.
        let servers = vec![
            McpServerInfo::probe("chrome", "unsupported", 3),
            McpServerInfo::probe("github", "notLoggedIn", 0),
        ];
        assert_eq!(
            format_reload_report(None, None, Some(&servers)),
            "로그인 필요: github"
        );

        // A failed reconnect must not be reported as a successful one.
        let failed = format_reload_report(
            Some("skills 조회 실패".to_owned()),
            Some("reload 거부".to_owned()),
            None,
        );
        assert!(failed.contains("MCP 재연결 실패 · reload 거부"), "{failed}");
        assert!(
            failed.contains("일부 목록을 갱신하지 못했습니다"),
            "{failed}"
        );
    }

    #[test]
    fn marketplace_sources_split_a_trailing_ref_but_leave_urls_alone() {
        assert_eq!(split_marketplace_ref("owner/repo"), ("owner/repo", None));
        assert_eq!(
            split_marketplace_ref("owner/repo@main"),
            ("owner/repo", Some("main"))
        );
        // An SSH URL's `@` separates the user, and a scheme or a path never
        // carries a ref, so none of these may be split.
        assert_eq!(
            split_marketplace_ref("git@github.com:owner/repo"),
            ("git@github.com:owner/repo", None)
        );
        assert_eq!(
            split_marketplace_ref("https://github.com/owner/repo"),
            ("https://github.com/owner/repo", None)
        );
        assert_eq!(
            split_marketplace_ref("./local/marketplace"),
            ("./local/marketplace", None)
        );
        assert_eq!(
            split_marketplace_ref("C:\\repos\\marketplace"),
            ("C:\\repos\\marketplace", None)
        );
    }

    #[test]
    fn skill_resolution_uses_the_exact_path_when_names_collide() {
        let response = json!({
            "data": [{
                "skills": [
                    { "name": "review", "path": "C:/one/SKILL.md", "enabled": true },
                    { "name": "review", "path": "C:/two/SKILL.md", "enabled": false }
                ]
            }]
        });

        assert!(resolve_skill(&response, "review").is_none());
        let skill = resolve_skill(&response, "C:/two/SKILL.md").expect("path match");
        assert_eq!(skill.name, "review");
        assert!(!skill.enabled);
    }

    #[test]
    fn management_writes_use_each_providers_native_protocol() {
        let (method, params) =
            mcp_toggle_request(SkillProvider::Claude, "claude-session", "browser", false);
        assert_eq!(method, "mcp/toggle");
        assert_eq!(params["sessionId"], "claude-session");
        assert_eq!(params["enabled"], false);

        let (method, params) = mcp_toggle_request(SkillProvider::Codex, "unused", "browser", true);
        assert_eq!(method, "config/value/write");
        assert_eq!(params["keyPath"], "mcp_servers.browser.enabled");
        assert_eq!(params["value"], true);

        let (method, params) =
            plugin_write_request("claude:sonnet", "browser@catalog", Some("project"), true);
        assert_eq!(method, "plugin/set-enabled");
        assert_eq!(params["scope"], "project");

        let (method, params) = skill_write_request(
            "C:/repo",
            SkillProvider::Codex,
            "C:/skills/review/SKILL.md",
            None,
            "user",
            false,
        )
        .expect("Codex skill request");
        assert_eq!(method, "skills/config/write");
        assert_eq!(params["path"], "C:/skills/review/SKILL.md");
        assert_eq!(params["enabled"], false);
    }

    #[test]
    fn a_resize_burst_lays_out_once_after_the_grid_stops_moving() {
        let mut resize = ResizeTracker::new((100, 30));
        let (columns, rows) = resize.size;

        resize.observe((columns, rows));
        assert!(!resize.pending(), "the same grid is not a resize");

        resize.observe((columns - 1, rows));
        resize.observe((columns - 2, rows));
        assert!(resize.pending(), "a relayout is owed");
        assert!(!resize.settled(), "but not while the drag is still moving");

        std::thread::sleep(ResizeTracker::SETTLE + Duration::from_millis(20));

        assert!(resize.settled(), "the size the drag ended on is laid out");
        assert!(!resize.settled(), "and only once");
        assert!(!resize.pending());
    }

    #[test]
    fn an_announced_resize_relayouts_even_when_the_grid_lands_back_where_it_was() {
        let mut resize = ResizeTracker::new((100, 30));
        let (columns, rows) = resize.size;

        // The host's reattach kick: rows down one, then straight back.
        resize.observe_announced((columns, rows - 1));
        resize.observe_announced((columns, rows));
        assert!(
            resize.pending(),
            "a net-zero bounce still owes a full repaint"
        );

        std::thread::sleep(ResizeTracker::SETTLE + Duration::from_millis(20));
        assert!(resize.settled(), "the screen is laid out again");
    }

    #[test]
    fn mouse_requests_preserve_wheel_scroll_and_route_left_drags() {
        let at = |kind, modifiers| MouseEvent {
            kind,
            column: 4,
            row: 7,
            modifiers,
        };

        assert_eq!(
            mouse_request(&at(
                MouseEventKind::Down(MouseButton::Left),
                KeyModifiers::NONE
            )),
            MouseRequest::SelectionStart(4, 7)
        );
        assert_eq!(
            mouse_request(&at(
                MouseEventKind::Drag(MouseButton::Left),
                KeyModifiers::NONE
            )),
            MouseRequest::SelectionUpdate(4, 7)
        );
        assert_eq!(
            mouse_request(&at(
                MouseEventKind::Up(MouseButton::Left),
                KeyModifiers::NONE
            )),
            MouseRequest::SelectionEnd(4, 7)
        );
        assert_eq!(
            mouse_request(&at(MouseEventKind::ScrollUp, KeyModifiers::NONE)),
            MouseRequest::Scroll(WHEEL_ROWS, 4, 7)
        );
        assert_eq!(
            mouse_request(&at(MouseEventKind::Moved, KeyModifiers::NONE)),
            MouseRequest::Hover(4, 7)
        );

        // Shift hands selection back to the terminal and cancels any app drag
        // that began before the modifier was pressed.
        assert_eq!(
            mouse_request(&at(
                MouseEventKind::Down(MouseButton::Left),
                KeyModifiers::SHIFT
            )),
            MouseRequest::CancelSelection
        );
        assert_eq!(
            mouse_request(&at(MouseEventKind::ScrollUp, KeyModifiers::SHIFT)),
            MouseRequest::Scroll(WHEEL_ROWS, 4, 7)
        );
        assert_eq!(
            mouse_request(&at(
                MouseEventKind::Down(MouseButton::Right),
                KeyModifiers::NONE
            )),
            MouseRequest::ContextClick(4, 7)
        );
    }

    #[test]
    fn clicking_blank_cells_after_a_link_does_not_open_it() {
        let click = |renderer: &mut Renderer, column| {
            let mut opened = None;
            for kind in [MouseEventKind::Down(MouseButton::Left), MouseEventKind::Up(MouseButton::Left)] {
                let event = MouseEvent { kind, column, row: 0, modifiers: KeyModifiers::NONE };
                renderer_mouse_action(renderer, &event, |click| {
                    if let MouseClick::Pick(Pick::OpenLink(target)) = click {
                        opened = Some(target);
                    }
                    Action::Tick(true)
                });
            }
            opened
        };
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        renderer.set_markdown_screen_for_test("[절차](https://example.com)", 80);

        assert_eq!(click(&mut renderer, 3).as_deref(), Some("https://example.com"));
        assert_eq!(click(&mut renderer, 40), None);
    }

    #[test]
    fn scroll_row_commands_hand_the_view_back_and_leave_the_rest_alone() {
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        assert_eq!(scroll_row_command(&mut renderer, "/scroll-row 12"), Some(true));
        // Already at the newest end, so nothing moves and nothing repaints.
        assert_eq!(scroll_row_command(&mut renderer, "/scroll-row end"), Some(false));
        assert_eq!(scroll_row_command(&mut renderer, "/scroll-row sync"), Some(true));
        assert_eq!(scroll_row_command(&mut renderer, "/scroll-row up"), Some(false));
        assert_eq!(scroll_row_command(&mut renderer, "/model claude"), None);
    }

}
