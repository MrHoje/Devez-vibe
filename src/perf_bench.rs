//! 성능 기준선 벤치. 평소 테스트에서는 건너뛴다. 렌더러가 표준 출력에 쓰므로
//! `cargo test --release perf_bench -- --ignored --nocapture --test-threads=1 > NUL`
//! 처럼 표준 출력을 버리고, 표준 오류로 나오는 결과만 본다.

use std::time::{Duration, Instant};

use crate::{
    agent::AgentMode,
    editor::Editor,
    renderer::{Block, BlockKind, HIDDEN_STATUS_LINE, LiveBlockView, RenderMode, Renderer, View},
    state::{DiffDisplayMode, ShellDisplayMode},
    theme::ThemeKind,
};

pub(crate) fn report(name: &str, mut samples: Vec<Duration>) {
    samples.sort();
    let total: Duration = samples.iter().sum();
    let at = |p: f64| samples[((samples.len() as f64 * p) as usize).min(samples.len() - 1)];
    eprintln!(
        "BENCH {name}: n={} median={:?} p90={:?} max={:?} total={:?}",
        samples.len(),
        at(0.5),
        at(0.9),
        samples[samples.len() - 1],
        total
    );
}

fn view(editor: &Editor) -> View<'_> {
    View {
        live_blocks: Vec::new(),
        overlay: None,
        plan_summary: None,
        auto_collapse_plan_for_large_questions: false,
        response_collapse: None,
        fold_progress_groups: false,
        cwd: String::new(),
        plan_active: false,
        plan_shimmer_phase: None,
        plan_agent: AgentMode::Standard,
        busy: false,
        editor,
        composer_preedit: "",
        composer_images: &[],
        queued_prompts: Vec::new(),
        steered_prompts: Vec::new(),
        subagents: Vec::new(),
        artifacts: Vec::new(),
        composer_highlights: Vec::new(),
        composer_placeholder: "",
        welcome: None,
        suggestions: Vec::new(),
        activity: None,
        activity_model: None,
        activity_phase: 0.0,
        waiting_for_response: false,
        stream_fade_tail: 0,
        activity_progress_phase: 0.0,
        footer: HIDDEN_STATUS_LINE.to_owned(),
        status_line: None,
        diff_reference_lines: None,
        composer_notice: None,
        composer_mode: None,
        chat_layout: true,
        shell_display_mode: ShellDisplayMode::Collapse,
        diff_display_mode: DiffDisplayMode::Collapse,
        side_panel_width: None,
        side_panel_prompts_expanded: true,
        side_panel_subagents_expanded: true,
        subagent_view: None,
        side_panel_diff: &[],
        side_panel_diff_selected: None,
        side_panel_diff_expanded: true,
        side_panel_integrations: Vec::new(),
    }
}

const RUST_SNIPPET: &str = r#"use std::collections::HashMap;

/// 사용자별 점수를 모아 상위 N명을 돌려준다.
pub fn top_scores(entries: &[(String, u32)], limit: usize) -> Vec<(String, u32)> {
    let mut totals: HashMap<&str, u32> = HashMap::new();
    for (name, score) in entries {
        *totals.entry(name.as_str()).or_default() += score;
    }
    let mut ranked: Vec<_> = totals
        .into_iter()
        .map(|(name, total)| (name.to_owned(), total))
        .collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    ranked.truncate(limit);
    ranked
}
"#;

fn answer_body(index: usize) -> String {
    format!(
        "## 변경 요약 {index}\n\n렌더러가 긴 답변을 그릴 때 **줄바꿈**과 `폭 계산`을 어떻게 하는지 \
         설명합니다. This paragraph mixes English words with 한국어 문장 so wrapping has to \
         handle both narrow and wide cells across a long line of text.\n\n\
         - 첫째 항목: 캐시된 줄을 다시 씁니다\n- second item with a [link](https://example.com/{index})\n\
         - 셋째 항목은 조금 더 길게 써서 화면 폭을 넘기도록 만든 문장입니다\n\n\
         ```rust\n{RUST_SNIPPET}```\n\n\
         | 항목 | 이전 | 이후 |\n|---|---|---|\n| 렌더 | 12ms | 3ms |\n| 메모리 | 40MB | 22MB |\n\n\
         마지막 문단입니다. 끝."
    )
}

/// 기준 코드에서 전체 렌더 1회가 수십 초 걸려도 벤치가 끝나도록 기록 길이를 정한다.
const TURNS: usize = 100;

fn transcript(turns: usize) -> Vec<Block> {
    (0..turns)
        .flat_map(|index| {
            [
                Block::new(BlockKind::User, "Claude", format!("질문 {index}: 렌더러 성능을 설명해 줘")),
                Block::new(BlockKind::Assistant, "Claude", answer_body(index)),
            ]
        })
        .collect()
}

/// 긴 기록 뒤에서 답변이 한 글자 묶음씩 자라는 스트리밍 프레임.
#[test]
#[ignore]
fn perf_bench_render_streaming() {
    let history = transcript(TURNS);
    let editor = Editor::default();
    let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
    renderer.set_terminal_size((120, 40));
    renderer.render(&history, view(&editor)).unwrap();

    let full = answer_body(999);
    let chars: Vec<(usize, char)> = full.char_indices().collect();
    let mut answer = Block::new(BlockKind::Assistant, "Claude", "");
    let mut samples = Vec::new();
    let mut shown = 0;
    while shown < chars.len() {
        shown = (shown + 4).min(chars.len());
        let end = chars.get(shown).map_or(full.len(), |(at, _)| *at);
        answer.body = full[..end].to_owned();
        let mut frame = view(&editor);
        frame.busy = true;
        frame.activity = Some("Working".to_owned());
        frame.live_blocks = vec![LiveBlockView { block: &answer, revision: end as u64 }];
        let started = Instant::now();
        renderer.render(&[], frame).unwrap();
        samples.push(started.elapsed());
    }
    report("render_streaming_120x40", samples);
}

/// 변화 없는 화면을 다시 그리는 비용(유휴 틱·애니메이션이 부르는 경우).
#[test]
#[ignore]
fn perf_bench_render_unchanged() {
    let history = transcript(TURNS);
    let editor = Editor::default();
    let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
    renderer.set_terminal_size((120, 40));
    renderer.render(&history, view(&editor)).unwrap();
    let samples = (0..100)
        .map(|_| {
            let started = Instant::now();
            renderer.render(&[], view(&editor)).unwrap();
            started.elapsed()
        })
        .collect();
    report("render_unchanged_120x40", samples);
}

/// 창 폭이 바뀔 때 전체 기록을 다시 줄바꿈하는 비용.
#[test]
#[ignore]
fn perf_bench_render_resize() {
    let history = transcript(TURNS);
    let editor = Editor::default();
    let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
    renderer.set_terminal_size((120, 40));
    renderer.render(&history, view(&editor)).unwrap();
    let samples = (0..4)
        .map(|index| {
            renderer.set_terminal_size((if index % 2 == 0 { 100 } else { 120 }, 40));
            let started = Instant::now();
            renderer.render(&[], view(&editor)).unwrap();
            started.elapsed()
        })
        .collect();
    report("render_resize", samples);
}

/// 처음 화면에 긴 기록을 올리는 비용(세션 재개).
#[test]
#[ignore]
fn perf_bench_render_resume() {
    let history = transcript(TURNS);
    let editor = Editor::default();
    let samples = (0..3)
        .map(|_| {
            let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
            renderer.set_terminal_size((120, 40));
            let started = Instant::now();
            renderer.render(&history, view(&editor)).unwrap();
            started.elapsed()
        })
        .collect();
    report("render_resume", samples);
}

#[test]
#[ignore]
fn perf_bench_syntax_highlight() {
    let source = RUST_SNIPPET.repeat(10);
    let samples = (0..200)
        .map(|_| {
            let started = Instant::now();
            assert!(crate::syntax::highlight(&source, "rust").is_some());
            started.elapsed()
        })
        .collect();
    report("syntax_highlight_rust_170lines", samples);
}

/// 렌더러는 코드 블록을 한 줄씩 강조한다(`highlight_code`). 실제 호출 방식대로 잰다.
#[test]
#[ignore]
fn perf_bench_syntax_per_line() {
    let python = "import os\n\n\ndef walk(root):\n    for name in os.listdir(root):\n        yield name\n";
    let lines: Vec<(&str, &str)> = RUST_SNIPPET
        .lines()
        .map(|line| (line, "rust"))
        .chain(python.lines().map(|line| (line, "python")))
        .collect();
    let mut highlighted = 0;
    let samples = (0..5)
        .map(|_| {
            let started = Instant::now();
            highlighted = lines
                .iter()
                .filter(|(line, language)| crate::syntax::highlight(line, language).is_some())
                .count();
            started.elapsed()
        })
        .collect();
    eprintln!("BENCH syntax_per_line: {} of {} lines highlighted", highlighted, lines.len());
    report("syntax_per_line_block", samples);
}

/// 도구 블록이 갱신되어 같은 id로 다시 확정될 때(셸 시작·결과, 파일 변경, 턴 끝)의 비용.
#[test]
#[ignore]
fn perf_bench_history_replacement() {
    let mut history = transcript(TURNS);
    let mut tool = Block::new(BlockKind::Tool, "Shell · cargo test", "running");
    history.push(tool.clone());
    let editor = Editor::default();
    let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
    renderer.set_terminal_size((120, 40));
    renderer.render(&history, view(&editor)).unwrap();
    let samples = (0..5)
        .map(|index| {
            tool.body = format!("running\nline {index}");
            let started = Instant::now();
            renderer.render(std::slice::from_ref(&tool), view(&editor)).unwrap();
            started.elapsed()
        })
        .collect();
    report("history_replacement", samples);
}

/// 긴 답변 끝에서 글자가 늘어나는 프레임. 답변 길이에 비례해 느려지는지 본다.
#[test]
#[ignore]
fn perf_bench_stream_frame_by_size() {
    let editor = Editor::default();
    for target in [2_000, 8_000, 32_000] {
        let mut full = String::new();
        let mut index = 0;
        while full.len() < target {
            full.push_str(&answer_body(index));
            full.push_str("\n\n");
            index += 1;
        }
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        renderer.set_terminal_size((120, 40));
        renderer.render(&transcript(10), view(&editor)).unwrap();
        let mut answer = Block::new(BlockKind::Assistant, "Claude", "");
        let base = full.len() - 40;
        let samples = (0..10)
            .map(|step| {
                answer.body = full[..full.floor_char_boundary(base + step * 4)].to_owned();
                let mut frame = view(&editor);
                frame.busy = true;
                frame.live_blocks = vec![LiveBlockView { block: &answer, revision: step as u64 }];
                let started = Instant::now();
                renderer.render(&[], frame).unwrap();
                started.elapsed()
            })
            .collect();
        report(&format!("stream_frame_{}b", full.len()), samples);
    }
}

/// 새 글자 없이 다시 그리는 프레임(페이드, 입력, 스크롤). 매번 revision을 올리면
/// 예전처럼 라이브 답변 전체를 다시 렌더하고, 그대로 두면 캐시를 쓴다.
#[test]
#[ignore]
fn perf_bench_stream_repaint_without_new_text() {
    let editor = Editor::default();
    let mut body = String::new();
    let mut index = 0;
    while body.len() < 32_000 {
        body.push_str(&answer_body(index));
        body.push_str("\n\n");
        index += 1;
    }
    let answer = Block::new(BlockKind::Assistant, "Claude", body);
    for (label, new_revision_each_frame) in [("rerender", true), ("same_revision", false)] {
        let mut renderer = Renderer::new(ThemeKind::Dark, RenderMode::Fullscreen);
        renderer.set_terminal_size((120, 40));
        renderer.render(&transcript(10), view(&editor)).unwrap();
        let samples = (0..30u64)
            .map(|step| {
                let mut frame = view(&editor);
                frame.busy = true;
                frame.stream_fade_tail = (step % 14) as usize;
                frame.live_blocks = vec![LiveBlockView {
                    block: &answer,
                    revision: if new_revision_each_frame { step } else { 0 },
                }];
                let started = Instant::now();
                renderer.render(&[], frame).unwrap();
                started.elapsed()
            })
            .collect();
        report(&format!("stream_repaint_32kb_{label}"), samples);
    }
}
