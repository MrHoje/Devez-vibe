# Claude Agent SDK 호환성 업데이트 절차

2026-09-11 소스의 SDK 선언은 [npm/package.json](../npm/package.json)을 기준으로 한다. 아래 확인 기록의 '최신'·'미배포'는 해당 날짜의 상태다. SDK 0.3.267·사용량 조회 변경은 [배포 기록](배포-버전-갱신.md)의 1.8.18, 한도 자동 재개는 1.8.22 기록에 후속 결과가 있다. 이번 문서 점검에서는 공개 서비스나 설치본을 다시 조회하지 않았다.

## 목적

Devez Vibe는 `@anthropic-ai/claude-agent-sdk`가 함께 배포하는 Claude Code 실행 파일을
브리지(`npm/bridge/claude-agent-sdk-bridge.mjs`)로 감싸 쓰는 독립 UI다. Claude Code가
업데이트되면 SDK 타입·제어 요청·이벤트 변화가 Devez Vibe에 영향을 주는지 확인하고,
필요할 때만 코드를 최신화한다.

자동 CI 감시는 사용하지 않는다. 유지보수자는 대화에서 다음처럼 지시한다.

```text
claude code 최신버전 변경사항 중 devezVibe에 적용대상 점검해서 처리해
Claude Agent SDK 업데이트 영향 확인해
```

## 작업 순서

1. 고정 버전과 npm 최신 버전을 확인한다.

   ```powershell
   node -e "console.log(require('./npm/package.json').dependencies['@anthropic-ai/claude-agent-sdk'])"
   npm view @anthropic-ai/claude-agent-sdk version
   ```

2. 최신 SDK를 임시 폴더에 받아 타입 정의를 대조한다. 실제 계약 변화는 CHANGELOG보다
   `sdk.d.ts`에 먼저 드러난다.

   ```powershell
   npm pack @anthropic-ai/claude-agent-sdk@<버전>
   tar -xzf anthropic-ai-claude-agent-sdk-<버전>.tgz
   git diff --no-index -- <기존-sdk.d.ts-절대경로> <임시-폴더>/package/sdk.d.ts
   ```

   위 다운로드·압축 해제는 별도 임시 폴더에서 실행한다. `git diff --no-index`의 종료 코드 1은 차이가 있다는 뜻이다. 사용자 눈에 보이는 변화는 `anthropics/claude-code`의 `CHANGELOG.md`로 함께 본다.

3. Devez Vibe에서 영향을 받을 지점을 대조한다.

   - `Query` 메서드(`setModel`·`applyFlagSettings`·`setPermissionMode`·`interrupt`·
     `mcpServerStatus`·`reconnectMcpServer`·`toggleMcpServer`)와 브리지 호출: `npm/bridge/claude-agent-sdk-bridge.mjs`
   - 모델 카탈로그와 브리지 기동: `src/claude.rs`
   - 런타임 분기와 turn 요청 조립: `src/backend.rs`
   - 이벤트 해석과 UI 상태: `src/state.rs`

4. 영향이 없으면 확인한 버전과 판단 근거를 이 문서의 `확인 기록`에 추가한다. 영향이
   있으면 코드를 수정하고 테스트를 추가한다.

5. 다음을 검증한다.

   ```powershell
   npm --prefix npm install
   node npm/bridge/claude-agent-sdk-bridge.mjs --self-test
   cargo test
   ```

6. 변경 사항과 검증 결과를 사용자에게 보고하고 확인 기록을 갱신한다.

## 신모델 반영

- Windows에서는 SDK 내장 Claude Code를 기본으로 사용하고, 설치된 `claude` 실행 파일이 더 새 버전일 때만 그쪽을 사용한다. 따라서 신모델은 먼저 SDK 버전 상향으로 반영 가능한지 확인한다.
- 실시간 모델 목록 조회가 실패해도 선택할 수 있도록 `src/claude.rs`의 예비 모델 목록을 함께 갱신한다.
- `/model` 순서는 브리지 `sortClaudeModels`가 표시명의 계열·버전으로 정한다. 계열별 최신을 Fable→Opus→Sonnet→Haiku→미등록 계열 순으로 먼저 두고 이전 버전은 그 아래 계열·버전 역순으로 둔다. 신모델에 ID별 순서를 추가하지 말고, 예비 목록은 이 순서대로 직접 배치한다.
- 새 모델 계열이면 브리지의 계열별 기능·표시명 정규화, 모델 검색 별칭, 렌더러 색상까지 함께 확인한다. 기존 계열이면 불필요한 분기를 추가하지 않는다.
- 기존 계열의 새 버전도 브리지의 모델 ID 정규식 두 곳을 확인한다. `claudeContextWindow`는 `[1m]` 없이 나오는 1M 모델을, `PROGRESS_UPDATE_MODEL`은 도구 사이 설명을 진행 알림 `thinking` 블록으로 보내는 모델을 정한다. 후자는 번들에서 읽을 수 없어 도구 두 번 사이에 설명을 요청하는 실제 턴으로 확인한다. 설명이 `reasoning` 항목으로 나오면 목록에 넣는다.
- 단가가 기존 계열과 다르면 `.knowledge/토큰사용량-단가-갱신.md` 절차를 따른다.
- 검증·배포 후에는 [배포 절차](배포-버전-갱신.md)에 따라 `dvz update`로 다음 실행 버전까지 전환하고 새 프로세스에서 확인한다. 기존 세션은 기존 모델을 유지하므로 필요하면 `/model`에서 바꾼다.

## 판단 기준

- **반영 필요**: 브리지가 호출하는 `Query` 메서드·보내는 제어 요청·해석하는 메시지
  형태가 바뀜.
- **반영 불필요**: Devez Vibe가 쓰지 않는 기능(엔터프라이즈 정책·게이트웨이·원격
  제어·크로스 세션 수신 등)이 추가됐거나 기존 동작이 호환됨.
- **버전 상향만으로 충분**: 결함 수정이 CLI 내부에 있어 고정 버전을 올리면 그대로
  들어옴.

## 브리지 단독 구동 검증

TUI를 띄우지 않고 실제 에이전트 동작을 확인할 때는 브리지를 stdio로 직접 돌린다.

- `node npm/bridge/claude-agent-sdk-bridge.mjs`를 자식 프로세스로 띄우고 요청을 한 줄
  JSON으로 보낸다. **요청의 `id`는 숫자여야 한다.** 문자열 id는 호스트 응답으로 분류돼
  조용히 무시되며 아무 응답도 오지 않는다.
- 순서는 `session/start`(`cwd`, `model`) → `session/prompt`(`input: [{type:"text",…}]`)다.
  stdin이 닫히면 세션이 정리되므로 파이프를 열어 둔다.
- `turn/subagents/updated` 알림의 `subagents` 배열이 하단 목록 그대로이므로, 행이 언제
  생기고 사라지는지 이 알림만 보면 된다.
- Haiku는 자동 승인 모드를 지원하지 않아 `session/start`가 `auto mode unavailable for this model`로
  실패한다. 단독 검증은 Sonnet처럼 자동 모드를 지원하는 모델로 한다.
- 호스트 요청(문자열 id)에는 같은 id로 `result`를 돌려준다. 일반 권한 카드의 거절은
  `{ permissions: {}, scope: "turn" }`이므로 `scope`만 보고 허용으로 판정하지 않는다.
  2026-10-08 전까지 브리지가 이 거절을 허용으로 처리했다(`approvalGranted`로 수정).
- `allowedTools`에 넣은 도구는 `canUseTool`을 거치지 않아 SDK가
  `CLAUDE_SDK_CAN_USE_TOOL_SHADOWED` 경고를 낸다. Task 도구는 의도된 경고다.

## 세션 분기 모델·추론 수준

- `session/fork`는 살아 있는 부모 세션의 `model`과 `effort`를 우선한다. 호출자가 넘긴 값은 부모가 브리지에 없을 때만 사용한다. 부모가 턴 사이에 모델이나 추론 수준을 바꾼 뒤 호출자의 시작 기본값이 남아 있어도 분기 세션은 부모의 현재 선택을 이어야 한다.

## 응답 중 세션 분기

2026-12-16에 Claude Code 2.1.347(SDK 0.3.346), Codex 0.177.4로 답변 출력 중과 명령 실행 중에 각각 분기해 확인했다.

- 두 제공자 모두 질문, 끝난 답변 블록, 도구 호출과 결과만 사본에 넣고 출력 중이던 답변은 뺀다. 실행 중이던 도구는 양쪽 모두 중단된 호출로 남는다. 원본 턴은 끝까지 진행된다.
- Codex `thread/fork`는 사본에 `turn_aborted`를 남겨 모델이 이전 턴이 끊긴 것을 안다. Claude `forkSession`은 표식이 없고 CLI가 `No response requested.`만 채워, 모델이 빠진 답변을 자기가 건너뛴 것으로 답했다. 그래서 브리지는 `session/fork` 때 부모 턴이 열려 있으면 `forkedMidTurn`을 세우고, 분기 세션의 첫 프롬프트 handoff 앞에 `FORKED_MID_TURN_TEXT`를 한 번 붙인다.
- handoff가 없는 입력(`session/compact`의 `/compact`)은 명령이 글 맨 앞에 있어야 하므로 안내를 붙이지 않고 다음 프롬프트로 미룬다.
- `/btw`는 응답 중 바로 분기하고 `/worktree`는 턴이 끝난 뒤 실행된다. 이 차이는 제공자와 무관하다.
- DevezCode의 방 포크는 `session/fork`를 쓰지 않고 기록 파일을 복사한다. 마지막 턴이 끝나지 않았으면 복사본에 직접 표식을 붙인다(Claude는 `isMeta` 항목, Codex는 `turn_aborted`). 규칙은 DevezCode `.knowledge/에이전트추가규칙.md`의 세션 포크 절에 있다.

## 턴 지침과 하위 에이전트 전달

- Claude Code는 사용자가 입력한 메시지(`origin.kind: "human"`)를 하위 에이전트에 `queued_command` 첨부(`forwardedIntent`)로 넘긴다. 1.11.99까지는 역할, 응답 언어, 자동 지식, 제공자 인계 내용을 메시지 앞에 붙여 이 첨부를 타고 하위 에이전트까지 전달됐다. 시스템 지침 `append`는 원래 전달되지 않는다.
- 2026-12-22부터 브리지는 이 내용을 `UserPromptSubmit` 훅의 `additionalContext`로 메인 세션에만 넣는다(`queueTurnContext`, `turnContextHook`). 하위 에이전트는 순정처럼 사용자 질문과 `CLAUDE.md`만 받는다. 프로젝트와 사용자의 `CLAUDE.md`에 적은 규칙은 계속 전달된다.
- 훅 출력은 하나당 1만 자를 넘으면 앞 2KB 미리보기만 남는다. 그래서 9,000자씩 나눠 훅 20개로 받는다. 훅은 추가 입력마다 한 번씩, 이미지만 보낸 입력과 `disableAllHooks` 설정에서도 불린다(CLI 2.1.354 실측).
- 메시지 앞에 붙는 글이 없어져 `/compact 설명`처럼 명령 이름으로 시작하는 일반 문장이 실제 명령으로 실행된다. 지침이 함께 온 입력이 `/`로 시작하면 줄바꿈 하나를 앞에 둬 막는다.
- 이전 버전에서 저장한 대화에는 `<devez_provider_handoff>`가 남아 있어 기록 표시의 `stripHandoff`는 유지한다. 새 기록에서 턴 지침을 집계하려면 `hook_additional_context` 첨부를 읽는다.
- 사용자가 고른 스킬 안내(`<devez-vibe-explicit-skills>`)는 메시지에 남아 하위 에이전트에도 보인다. 2026-12-22에 사용자가 그대로 유지하기로 했다. Codex는 메인 대화를 복사하는 구조라 이 변경의 대상이 아니다([Codex 확인 결과](Codex-CLI-호환성-업데이트.md)의 "하위 에이전트에 넘어가는 지침").
- 순정 비교(2026-12-22, CLI 2.1.354): 순정 `claude -p`와 브리지에서 같은 `general-purpose` 하위 에이전트를 만들어 기록을 대조했다. 시스템 프롬프트, `CLAUDE.md`, 스킬 목록, 전달된 질문이 같았다. 차이는 DevezVibe가 더한 도구(`chrome-devtools`, `devez-computer`, `claude-artifacts`)와 임시 폴더 경로 안내뿐이다. 스킬 목록과 도구는 순정에서도 하위 에이전트에 넘어간다.
- 캐시(같은 날 실측): `general-purpose`는 시스템 프롬프트와 도구(메인 23개, 하위 21개)가 메인과 달라 메인의 캐시를 쓰지 못한다. 첫 요청의 캐시 읽기는 수정 전, 수정 후, 스킬 안내 포함 모두 0이었다. 메시지에 지침을 남겨도 캐시 이득은 없고, 뺀 뒤 첫 요청이 39,863토큰에서 38,755토큰으로 줄었다. 대화를 그대로 이어받는 `fork`는 첫 요청의 약 99%를 캐시에서 읽으며 수정 전후가 같다(53,974토큰 중 53,213, 53,950토큰 중 53,188).
- Claude Code는 이전 사용자 메시지도 함께 넘기므로, 수정 전에 시작한 대화를 재개하면 예전 메시지에 붙은 지침은 계속 넘어간다.
- 검증(2026-12-22): 실제 브리지에서 추가 입력, 재개, 이미지만 보낸 질문, 11만 9천 자 인계, 압축 뒤 질문 모두 메인이 지침을 지켰다. 같은 실행 파일로 3회씩 잰 시작과 응답 시간은 변경 전과 차이가 없었다. 턴 도중 자동 압축 직후의 지침 준수는 확인하지 않았다.

## 워크트리 이동과 브랜치 표시

- 컴포저 위 브랜치는 네 제공자 모두 에이전트가 마지막으로 일한 작업 트리를 따라간다. 판정은 `src/worktree.rs`의 `worked_root` 한 곳에서 한다. 대화의 `cwd`는 그대로 둔다. 바꾸면 재개, 세션 목록, 스킬 조회 기준까지 달라진다.
- 모델은 전용 이동 도구보다 셸을 훨씬 자주 쓴다. 이 PC의 Claude 기록에서 2026년 12월에 작업 트리로 옮겨 간 다섯 세션은 모두 셸이었고, `EnterWorktree`를 쓴 대화는 11월 25일이 마지막이었다. 1.11.118까지 표시가 바뀌지 않던 이유다.
- 폴더를 알리는 방식은 제공자마다 다르다(2026-12-25 실측).

| 제공자 | 신호 |
|---|---|
| Codex 0.180.0 | `commandExecution.cwd`. 첫 이동은 `$wt = …; Set-Location $wt`처럼 명령 안에서만 하기도 한다. `thread/settings/updated`는 추론 수준만 바꿔도 원래 폴더를 다시 알리므로 이동 신호로 쓰면 표시가 풀린다. |
| Claude Code 2.1.358 | 셸 결과에 폴더가 없어 브리지가 `PostToolUse` 훅의 `cwd`를 완료 항목에 붙인다. `CwdChanged` 훅은 SDK 콜백으로 오지 않았다. 프로젝트 밖에 다녀온 셸은 CLI가 원래 폴더로 되돌리고 `stderr`에 `Shell cwd was reset to`를 남기는데, 이는 돌아온 것으로 보지 않는다(`cwdMoved`). `EnterWorktree`와 `ExitWorktree`는 `thread/folder/moved`로 보낸다. |
| OpenCode 2.6.7 | 셸 `rawInput`의 `cwd` 또는 `workdir`. 모델이 `opencode.session.move`로 대화를 옮긴 것은 `rawOutput.metadata.toolCalls`에만 남아 `thread/folder/moved`로 바꿔 보낸다. 자체 `worktree_create`는 브랜치 없는 작업 트리를 만들어 커밋 해시로 보인다. |
| Antigravity 1.6.4 | 셸을 이어 쓰지 않고 보통 폴더도 주지 않는다. 명령 안의 `Set-Location`과 수정한 파일 경로로 안다. |

- 옮겨 간 근거는 작업 트리에서 실행한 명령, 그 안의 파일 수정, `cd`류나 `git worktree add`의 대상이다. 돌아온 근거는 원래 폴더의 파일 수정, 커밋이나 병합 같은 Git 변경, Claude 셸이 스스로 돌아온 경우다. 원래 폴더에서 조회나 빌드만 한 것은 근거가 아니다. 폴더를 정하지 않은 명령은 작업 트리에서 일하는 중에도 원래 폴더에서 돌아, 근거로 삼으면 턴 끝마다 표시가 풀린다.
- 브랜치 없는 작업 트리(기준 비교용), 다른 저장소의 작업 트리, 이동 문장 밖에 나온 경로는 따라가지 않는다.
- 다시 연 대화는 기록의 마지막 근거로 되살린다. Claude 기록에는 실행 폴더가 없어 폴더를 모르는 `git commit`은 근거에서 뺀다. OpenCode와 Antigravity는 `session/load`가 재생한 도구 호출에서 찾아 `thread.workFolder`로 넘긴다.
- 검증: 네 제공자로 만들기만 한 턴, 수정, 원래 폴더 조회, 병합 복귀, 새 연결로 다시 열기를 실제로 돌려 모두 맞았다. 실제 Claude 세션 3개의 항목 1,075개를 재생하면 전환은 22번이고, 턴이 끝날 때의 표시는 모두 그때 일하던 곳이었다. CLI를 올릴 때는 위 표의 필드와 되돌림 문구가 그대로인지 확인한다.
- `EnterWorktree`로 들어간 뒤 세션 기록은 `~/.claude/projects/<워크트리 경로>/`에 저장된다. 세션 ID로 기록을 찾을 때는 원래 프로젝트 폴더만 보지 않는다.

## MCP 시작 실패와 인증

- SDK는 MCP 서버를 세션 시작 뒤 비동기로 연결한다. Codex의 `mcpServer/startupStatus/updated` 같은 알림이 없고, 실패 사유는 `mcpServerStatus()`의 `failed`+`error`로만 알 수 있다. 매 턴 `system/init`의 `mcp_servers`에는 상태만 있고 오류 문구가 없다.
- 인증이 필요하거나 만료된 서버는 `error` 없이 `needs-auth`로 온다. claude.ai 커넥터는 `scope`/`source`가 `claudeai`이며, claude.ai 설정에서만 승인할 수 있다.
- SDK `Query`에는 MCP OAuth 메서드가 없다. DevezVibe의 Claude `/mcp login`은 `reconnectMcpServer`만 호출하며, 이 호출로 로그인이 실제로 진행되는지는 확인하지 않았다.
- 윈도우에서 브리지는 기본 프로필을 쓰는 `chrome-devtools-mcp`를 같은 이름의 SDK `mcpServers`로 넘겨 공유 창에 연결한다. SDK를 올릴 때는 사용자·로컬 등록이 각각 하나만 뜨는지, 프로젝트에서 끈 이름(`disabledMcpServers`)이 꺼진 상태를 유지하는지, 워크트리와 하위 폴더의 로컬 등록을 원본 저장소 루트로 찾는지 확인한다. 격리 옵션을 포함한 한 줄 셸 명령은 원래 등록으로 남고 별도 서버가 생기지 않아야 한다. 실측 기록은 [크롬 작업 창 로그인과 프로필 관리](Claude-Codex-크롬-로그인과-프로필.md)에 있다.
- MCP 시작 실패는 사용자 요청(2026-10-02)으로 채팅 경고를 띄우지 않고 `/mcp` 목록에만 표시한다. 1.9.36에서 브리지가 세션 시작 후 상태를 조회해 경고를 보내게 했지만, claude.ai 커넥터마다 경고가 떠서 제거했다. Claude `/mcp` 목록은 실패·인증 필요 서버를 직접 포함하므로 별도 감시가 필요 없다.

## 턴 오류 종류

- 실패한 API 호출은 `assistant` 메시지의 `error`(`authentication_failed`, `rate_limit`, `overloaded` 등)로 종류를 알리고, 이어지는 `result`의 `errors`에 `API Error: 401 {...}` 같은 원문이 온다. 브리지는 `authentication_failed`일 때 턴 오류에 Codex와 같은 `codexErrorInfo: "unauthorized"`를 붙이고, 호스트는 이를 재로그인 안내로 바꾼다.
- 같은 오류 문구가 `assistant` 본문 텍스트로도 와서 답변처럼 표시되는지는 번들 CLI가 실행 파일이라 확인하지 못했다.

## 응답 중 추가 입력과 턴 경계

- 실행이 시작되기 전에 중단된 질문에는 `result`가 오지 않는다. 세션의 첫 질문은 MCP 준비를 기다리느라 실행까지 10초 넘게 걸리기도 해 Esc가 그 사이에 들어가기 쉽다(2.1.358 실측). 중단 응답의 `cancelled`에 턴을 연 입력의 uuid(`turn.promptUuid`)가 있으면 브리지가 턴을 바로 끝낸다. 이전에는 턴이 열린 채 남아, 다시 보낸 질문이 그 턴에 합류하고 `X Interrupted`가 완료 뒤에도 남았다. 추가 입력만 취소됐으면 실행 중인 턴의 `result`를 기다린다.
- 도구 실행 사이에 들어온 추가 입력은 CLI가 현재 실행에 흡수한다. 마지막 답변 중에 들어오면 `result`를 먼저 보내고 별도 실행으로 답한다. 브리지가 그 `result`에서 턴을 닫으면 다음 첫 프레임까지 dvz와 DevezCode 스피너가 꺼지고 완료 기록이 남았다.
- `result.queued_turn_count`가 0보다 크면 별도 실행이 이어진다는 뜻이다. 번들 CLI 0.3.283은 결과 시점의 명령 대기열에서 이 값을 채운다. 결과 직후에 읽힌 입력은 0으로 올 수 있어, 0일 때 추가 입력 부채를 지우면 그 답이 턴 없이 버려진다.
- SDK 갱신 때 이 필드가 빠지면 같은 공백이 다시 생긴다. DevezCode 스피너는 dvz가 쓰는 방 상태 파일만 따르므로, 이런 증상은 호스트보다 브리지의 턴 알림부터 본다.
- 실행에 흡수된 추가 입력은 `user` 행이 아니라 `queued_command` 첨부(`origin.kind: "human"`)로만 저장된다. 첨부의 `timestamp`는 전달된 때가 아니라 입력한 때다. 하위 에이전트로 넘어간 사본은 `origin.kind`가 `unclassified`라 구분된다. 1.11.135까지는 이 첨부를 세션 간 응답 턴에서만 되살려, 다시 연 대화에 작업 중에 보낸 질문이 보이지 않았다.
- 재개 기록(`historyState`)은 이 질문을 새 턴이 아니라 돌던 턴의 `userMessage`로 넣고, 걸린 시간(`startedAt`, `completedAt`)을 질문마다 싣는다. 턴을 나누면 글 없이 도구만 쓰다 끊긴 앞 질문이 취소한 요청으로 분류돼 사라진다. 2026-12-29에 저장된 대화 701개를 수정 전후로 되살려 비교했을 때 질문 1,072건이 더해진 것 말고는 차이가 없었고, 앞 질문이 글 없이 끊긴 경우가 63건이었다.
- 첫 질문의 시작은 CLI가 `user` 행을 쓴 때라 Enter를 누른 때보다 늦다. 그보다 먼저 끼워 넣으면 첫 질문의 시간은 비고, `Completed`의 전체 시간이 끼워 넣은 질문의 시간보다 짧게 보일 수 있다(질문을 끼워 넣은 턴 838개 중 2개).

## 비정상 종료 후 자동 재개와 추가 질문 누락

### 증상과 진단 — 2026-12-15

- 화면에 `Claude Code restarted (1/3)`가 뜬 뒤 답변 없이 `Completed`가 보였다는 보고가 있었다. 이 안내는 호스트가 재시도를 예약할 때 표시한다. 실제 전달 여부는 앱의 `session-history`와 Claude 세션의 JSONL을 함께 확인한다.
- 당시 기록에서 자동 재개 요청은 14시 50분 14초에 저장됐고 사용자가 직접 쓴 ‘이어서’는 20초에 대기열에 들어갔다. 충돌 직전 추가 질문은 앱 기록에만 남았다. Claude의 `queue-operation`에 `enqueue`가 있어도 질문 본문이 `user` 또는 `queued_command`로 저장되기 전에 종료되면 세션을 다시 열어도 그 질문은 빠진다.
- 당시 브리지의 `result` 원문은 남아 있지 않아 조기 완료를 일으킨 신호는 확정하지 못했다. 이전 작업의 완료가 재개 요청을 닫을 수 있는 경우는 별도 시험에서 확인했다.

### 복구 기준

- 호스트의 `src/state.rs`는 브리지가 `claudeExit`로 알린 Windows 충돌(`crash`), 복구 가능한 종료 코드 1(`exit_1`), 무응답(`unresponsive`)에 한해 연속 3회까지 재개한다. `src/main.rs`의 `note_turn_prompt`는 마지막 사용자 입력을 유지하고, `src/backend.rs`는 `claudeCrashRestart`를 브리지의 `crashRestart`로 전달한다.
- 종료 코드 1은 SDK의 오류 종류와 표준 오류·종료 메시지에서 인증·설정 실패 단서를 먼저 찾는다. 사용자가 직접 중단했거나 한도 초기화를 기다리는 경우에는 재개하지 않는다. 오류 원문이 없으면 종료 코드 1의 인증·설정 원인을 완전히 구분할 수 없다.
- 호스트가 20초 동안 진행 알림을 받지 못하면 `session/turnStatus`로 확인한다. 브리지의 `mcpServerStatus`가 거절되거나 80초 안에 응답하지 않으면 같은 턴인지 확인하고 해당 CLI만 종료한다. SDK의 `close()`만 호출하면 종료 유예 중 이전 프로세스가 다시 작업할 수 있다. `spawnClaudeCodeProcess`로 받은 자식 프로세스의 종료 요청이 실패하면 중복 실행을 막기 위해 재개하지 않는다. 모델 응답이 늦어도 CLI가 상태 조회에 답하면 계속 기다린다.
- 재연결 중에는 `Restarting`, 새 턴이 시작되면 `Working`, 최종 실패 시 `Failed`로 표시한다. Windows에서는 `%APPDATA%\DevezVibe\claude-recovery.jsonl`의 UTC 시각, 버전, 호스트 PID, 세션 ID, 시도 횟수, 결과, 원인 분류, 종료 코드를 대조한다. 요청·응답 본문과 표준 오류 원문은 이 로그에 쓰지 않는다.
- 브리지의 `pushUserInput`은 전송한 입력마다 UUID를 부여한다. 충돌 시 `rememberCrashedInputs`는 이전에 복구 중이던 입력과 이번에 전송한 입력, 아직 전송하지 않은 대기 질문을 세션별로 `crashedInputs`에 최대 60초 보관한다. 호스트가 다시 만드는 이어하기 문구는 대기 질문에서 제외한다. 브리지까지 종료되거나 보관 시간이 지나면 전사에 없는 입력은 복원할 수 없다.
- 재연결 전에 복구 기록을 꺼내면 초기화 실패 때 질문이 사라진다. `createSession`이 성공한 뒤에만 `takeInterruptedInputs`가 전사의 `user.uuid`와 `queued_command`의 `attachment.source_uuid`를 대조해 미저장 입력을 `session.recovery`로 넘긴다. 첨부 자체의 UUID로 비교하면 이미 반영한 질문을 또 보낼 수 있다.
- 재개 요청이 전송되기 전에 다시 충돌하면 대기 중인 복구 기록을 다시 보관한다. `runPrompt`는 자동 재개 시 미저장 입력을 한 번만 합치고, 뒤에 대기하던 질문은 원래 순서대로 별도 전송한다. 사용자가 중단한 입력은 다시 보내지 않는다.
- 재개 중 `processResult`는 `user_message_uuid`와 `user_message_uuids`에 `restartUuid`가 있는지 확인한다. 일치하는 값이 없고 다른 입력 ID 또는 작업 통지(`task-notification`)가 확인되면 성공과 오류 모두 무시한다. 현재 요청의 오류와 사용자 중단은 그대로 처리한다. 식별자와 작업 통지 표시가 모두 없으면 기존 완료 처리를 따른다.

### 회귀 확인

- 격리된 Windows 터미널에서 실제 Claude Code와 로컬 모의 API를 사용했다. 추가 질문을 대기열에 넣은 직후 시험용 CLI를 강제 종료하면 수정 전에는 재개 요청에서 질문이 빠졌다. 수정 후에는 직접 ‘이어서’를 입력하지 않아도 질문이 한 번 전달됐다. 도구 실행 중 이미 반영된 질문도 재개 후 한 번만 포함됐다.
- 재개 직후 이전 작업의 완료 신호를 주입해도 응답 대기 중에는 화면이 `Working`, DevezCode 상태 파일이 `running`을 유지했다. 모의 답변이 나온 뒤 `Completed`와 `idle`로 바뀌었다. 다음 프롬프트 제안용 호출은 재개 요청 횟수에서 제외한다.
- 재검수에서는 첫 재연결 때 백그라운드 작업 대기를 모의하고 질문을 하나 더 넣은 뒤 시험용 CLI를 두 번째로 강제 종료했다. 이전 요청의 성공과 오류를 주입해도 두 번째 재개에서 원래 질문과 대기 질문이 순서대로 한 번씩 전달됐다. 재연결 초기화 실패와 재개 요청 직전 충돌은 브리지 자체 검사에서 모의했다.
- 당시 `node npm/bridge/claude-agent-sdk-bridge.mjs --self-test`와 Rust 검사 1,788개가 통과했고 38개는 기본 제외였다. 실제 모델 응답과 배포 설치본은 이 시험에서 확인하지 않았다.

### 무응답과 종료 코드 1 추가 검수 — 2026-12-15

- 설치본 1.11.79에서 시험용 CLI가 무응답이거나 종료 코드 1로 끝나면 다음 요청이 전송되지 않고 오류 아래에 `Completed`가 표시됐다. 당시 사용자가 수동 재개한 세션은 도구 실행 결과가 기록되지 않았고 종료 코드가 남지 않아 어느 경우였는지 확정하지 못했다.
- 격리된 터미널에서 수정본과 실제 Claude Code, 로컬 모의 API로 확인했다. 시험용 CLI를 일시 정지하자 마지막 진행 후 약 100초에 이전 프로세스가 사라지고 재개됐다. 종료 코드 1과 Windows 충돌 코드 3221225477에서도 원래 요청과 추가 질문이 한 번씩 전달됐다. 연속 종료 시 최초 요청 뒤 3회만 재개하고 `Failed`로 끝났다.
- 인증·설정 오류를 표준 오류에 주입한 시험과 무응답 중 Esc 시험에서는 추가 요청이 없었다. 로그에 요청 본문과 시험용 키가 없는지 확인했다. 중단된 도구가 이미 외부에 반영한 작업까지 되돌리거나 중복을 방지한다는 보장은 없다.

## 다음 프롬프트 제안

- 브리지는 `promptSuggestions`를 켜고(호스트의 `/prompt-suggestions` 설정을 세션 시작 파라미터로 받음), `result` 뒤에 오는 `prompt_suggestion` 메시지를 `claude/promptSuggestion` 알림으로 넘긴다. 그사이 다음 턴이 시작됐으면 버린다.
- SDK는 첫 턴, API 오류 직후, plan 모드, 사용 한도 근접 시, `CLAUDE_CODE_ENABLE_PROMPT_SUGGESTION=false`, settings의 `promptSuggestionEnabled: false`에서 제안을 보내지 않는다. 이때 제안이 안 보이는 것은 정상이다.
- 설정을 바꿔도 이미 열린 세션의 쿼리 옵션은 그대로다. 번들 CLI는 시작 시 `promptSuggestions && (환경 변수 또는 설정)`으로 앱 상태를 한 번 정하므로, 끄면 호스트가 표시만 즉시 막고 생성은 다음 세션부터 멈춘다. 꺼진 채 시작한 세션은 다시 켜도 다음 세션부터 제안이 온다. 턴마다 `applyFlagSettings({ promptSuggestionEnabled })`로 실시간 반영되는지는 검증하지 못해 쓰지 않았다.

## 하단 실행 목록과 워크플로

- 순정 Claude Code 2.1.296 대화형 화면은 입력창 아래 패널에 백그라운드 에이전트를 한 줄씩, 워크플로는 워크플로마다 집계 한 줄(이름·진행 막대·완료/전체 에이전트·경과 시간·토큰)로 그린다. 워크플로 내부 에이전트는 작업(task)이 아니어서 개별 행이 없고 `/workflows`나 인라인 트리(ctrl+o)에서만 보인다. `N background tasks` 알약은 워크플로를 빼고, coordinator 패널이 켜져 있으면 백그라운드 에이전트도 뺀다.
- SDK에서도 워크플로는 `task_type: local_workflow` 작업 하나로만 온다. 백그라운드로 시작한 작업은 `background_tasks_changed` 스냅숏이 `task_started`보다 먼저 오고, `task_started`의 `tool_use_id`는 Workflow 도구 호출 id다. 스크립트 Monitor는 `kind: monitor`인 `local_bash` 작업이라 스냅숏 종류만으로는 Bash와 구분되지 않으므로, 묶인 도구 이름으로 Monitor 행을 가린다.
- 스냅숏이 만든 `Workflow`·`Monitor` 행은 `task_started`로 그 도구 호출 id에 묶인다. 2026-10-12 이전 브리지는 Agent·Task·Bash가 아닌 도구 결과마다 그 id로 행을 지워, 접수 결과가 오자마자 행이 사라졌다. 스냅숏은 구성원이 바뀔 때만 다시 오므로 지워진 행은 돌아오지 않는다. 그런 도구의 결과는 백그라운드 행을 지우면 안 되고, 종료 통지와 다음 스냅숏만 행을 거둔다.
- 행이 하나라도 남아 있으면 `host_children_busy`로 DevezCode 방 상태가 running이다. 그동안 DevezCode는 완료 카드·유휴 세션 자동 정지·외부 터미널 열기를 미루고 세션을 닫을 때 확인 창을 띄우며, dvz는 역할 전환을 막는다. 끝나지 않는 Monitor나 개발 서버 같은 백그라운드 명령도 같은 취급이며, 사용자가 멈출 때까지 남기는 것을 맞다고 정했다(2026-10-12).
- 백그라운드 명령(작업 id `b…`)은 도는 동안 CLI를 idle로 둔다. 끝나면 행이 먼저 빠지고, CLI가 그 결과로 시작한 실행은 첫 프레임에서야 턴을 연다. 2026-12-15 DevezCode 완료 기록에서 같은 프롬프트 카드가 두 번 찍힌 dvz 방 5건이 모두 이 경우였고, 카드는 완료 통지 1초 뒤에 찍힌 뒤 스피너가 다시 돌았다. `claude/session/state`의 running이 행이 남아 있거나 마지막 행이 빠진 지 3초(`CHILD_RESULT_RUN_GRACE`) 안에 오면 `runtime_children`을 켜 CLI의 idle까지 바쁨을 유지한다. running이 그보다 늦게 오는 경우와 실제 앱 화면은 확인하지 않았다.
- 유휴 상태의 행 스피너는 DevezCode에서만 부분 갱신으로 돈다. 외부 터미널은 한글 조합 미리보기를 스스로 그려 커서를 숨겼다 켤 때마다 지울 수 있어(실화면 미확인), 유휴 줄은 경과 초가 바뀔 때만 다시 그린다. 오버레이·측면 패널 계획·인라인 모드·BTW처럼 부분 갱신이 안 되는 화면에서는 `TickResult.spinner_only`가 매 tick 전체 다시 그리기로 넘어가는 것을 막는다.

## 자동 모드 검사 불가 승인

- Claude Code 2.1.339부터 순정 대화형 화면은 자동 모드의 안전 검사를 할 수 없을 때 거절하지 않고 사용자에게 묻는다. SDK는 `askWhenAutoModeCannotCheck: true`일 때만 같은 동작을 하며, 그 호출을 `canUseTool`에 `autoModeUnchecked: true`로 넘긴다. 브리지의 권한 요청은 모두 호스트 카드로 사람에게 가므로 이 옵션을 켠다. 검사가 실패하거나 시간 초과된 호출, 자동 모드 거부 규칙에 걸린 호출은 여전히 거절된다.
- 이 승인은 그 호출에만 적용되고, 함께 보낸 권한 갱신은 CLI가 버린다. 브리지는 `suppressAlwaysAllowRule`과 같게 영구 허용 선택지를 숨기고 `updatedPermissions`를 보내지 않는다. 카드 제목과 이유는 CLI가 보내는 문구(번들 문자열 "Auto mode couldn't check this action, so it needs your approval" 등)를 그대로 쓴다.
- 거절로 끝나는 검사 불가 호출이 실행 전체를 오류로 끝내지 않도록 `CLAUDE_CODE_DISABLE_UNCHECKED_ACTIONS_ERROR=1`은 유지한다.
- SDK 0.3.346은 권한 요청에 `nonBlocking`(턴이 끝난 뒤 자동 모드가 막은 호출처럼 CLI가 답을 기다리지 않는 요청)도 넘기지만 공개 `CanUseTool` 타입에는 없다. 브리지는 일반 카드로 보여 주며, 실제로 오는 조건은 확인하지 않았다.

## advisor 설정

- 호스트의 `/advisor` 선택은 Devez Vibe `settings.toml`의 `claude_advisor`에 별칭(`fable`, `opus`, `sonnet`)이나 빈 값(끔)으로 저장한다. 값이 없으면 브리지에 보내지 않아 Claude Code 자신의 `advisorModel` 설정이 그대로 적용된다. 백엔드는 이 값을 프롬프트마다 읽어 `session/prompt`의 `advisorModel`로 보내고, 브리지는 값이 바뀐 프롬프트에서만 `applyFlagSettings({ advisorModel })`를 부른다.
- 시작 옵션 `settings.advisorModel`(argv `--settings`)로 넣은 값은 나중에 `applyFlagSettings({ advisorModel: null })`로 지워지지 않았다. 덮어쓰기 층에 넣은 값은 `null`, `""`, `"off"` 모두 advisor를 끈다. 그래서 브리지는 시작 옵션을 쓰지 않고 덮어쓰기 층만 쓰며, 끔은 사용자 설정의 값까지 누르도록 `""`로 보낸다. 사용자 `settings.json`에 값이 있을 때 `""`가 그 값을 누르는지는 확인하지 못했다. 인증 정보가 없는 설정 폴더로 돌린 점검에서는 어떤 값도 붙지 않아 판단할 수 없었고, 플래그 층이 사용자 설정보다 우선한다는 설명에 기대 정했다.
- 실제로 붙는 advisor는 `getSettings().applied.advisor`(공개 타입에 없는 내부 필드)로 알 수 있고, 붙지 않으면 `null`이다. 2026-12-14 Claude Code 2.1.346 점검에서 Sonnet 5.5에 Opus, Opus 5.5에 Fable, Fable 5.2에 Fable은 붙었고, Opus에 Sonnet, Fable에 Opus는 `null`이었다. 모델 값 `opus[1m]`, `claude-opus-5`, `default`에도 Fable이 붙었다. 2026-12-27 Claude Code 2.1.358에서는 Opus 5.6에 Fable과 Opus, Sonnet 5.6과 Haiku 5.5에 셋 모두, Fable 5.2에 Fable만 붙었고, Opus에 Sonnet은 여전히 `null`이었다.
- CLI는 붙일 수 없는 advisor를 조용히 버린다. 브리지는 모델과 advisor 조합이 바뀐 첫 프롬프트에서 한 번 `applied.advisor`를 읽고, `null`이면 `claude/advisor/unavailable`을 보낸다. 호스트는 경고만 띄우고 저장한 선택은 그대로 둔다.
- 점검할 때는 `prompt`에 끝나지 않는 async generator를 넣어 `query()`를 띄우고 `getSettings()`의 `applied`만 읽는다. 프롬프트를 보내지 않으므로 토큰을 쓰지 않는다.
- CLI 내부 문자열 기준으로 advisor는 공개 별칭(opus, sonnet, fable)이나 순위가 있는 모델만 받고, 순위가 없는 모델 id는 `CLAUDE_CODE_ENABLE_EXPERIMENTAL_ADVISOR_TOOL=1`이 필요하다. `CLAUDE_CODE_DISABLE_ADVISOR_TOOL`로 끌 수 있다. 순정 CLI의 `/advisor`는 대화 도중 advisor 모델을 바꾸면 `/clear`나 `/compact` 전까지 이미 선언한 도구를 유지하고, 켜고 끄기는 바로 반영한다고 안내한다.

## 확인 기록

### 2026-12-27 SDK 0.3.358(Claude Code 2.1.358) 상향, 브리지 코드 변경 없음, 1.11.123

- 0.3.354에서 0.3.358까지 `sdk.d.ts`, `sdk-tools.d.ts`를 비롯한 타입 정의 6개가 모두 같다. 변경 이력도 2.1.355부터 2.1.357까지는 오류 수정이라고만 적혀 있다. 2.1.358은 윈도우 자동 모드가 `cd out && rm -rf *`처럼 지울 대상이 풀려 쓰이지 않은 Git Bash `rm`을 묻거나 거절하지 않고 검사하게 했다. CLI 내부 판정이라 버전 상향으로 들어오며 재현하지 않았다.
- 새 브리지로 조회한 실제 목록은 이전과 같은 14개이고, 이 계정의 기본만 Opus 5.5에서 Opus 5.6으로 바뀌었다. 예비 목록과 1M 판정은 그대로 두었다. 2026-12-27에 조회한 공식 요금표도 단가 표와 같다.
- 타입이 같아도 실행 파일은 바뀌므로, 브리지가 기대는 설정과 알림 이름 13개(`askWhenAutoModeCannotCheck`, `queued_turn_count`, `Shell cwd was reset to` 등)가 새 실행 파일에도 같은 횟수로 있는지 대조했다.
- 같은 이름 MCP 대체는 격리한 `CLAUDE_CONFIG_DIR`과 시험용 서버로 확인했다. 저장소 루트, 하위 폴더, 워크트리 모두 이름마다 SDK 쪽 서버 하나만 뜨고(scope `dynamic`), 끈 이름은 꺼진 채였으며, 로컬 등록은 원본 저장소 루트에서 찾았다.
- 2026-12-22에 남겨 둔 5.6 모델의 advisor 조합을 확인해 [advisor 설정](#advisor-설정)에 적었다.
- 설치된 `claude`도 2.1.358이라 번들과 같다.
- 검증: 브리지 자체 검사, Rust 전체 1,901개 통과와 42개 기본 제외, 실제 `live_claude_auto_permission_mode`와 `live_claude_released_session_restores_saved_turn` 통과.

### 2026-12-22 SDK 0.3.354(Claude Code 2.1.354) 상향, Opus 5.6과 Sonnet 5.6 반영, 1.11.96

- 0.3.353에서 0.3.354까지 `sdk.d.ts` 차이는 추가뿐이다. alpha 함수(`copyTranscriptForFork`, `copySubagentsForFork`, `loadRemoteControlHost`, `readUsageStats`)와 그 타입, 샌드박스 파일 시스템 `ask`, 네트워크 규칙 `yesCovers`, 주석 변경이다. `sdk-tools.d.ts`는 Glob, Grep 출력 `stoppedByMessage`, `ScheduleWakeup` 출력 `outsideLoop` 추가다. 시작 실패 사유 목록은 같고 브리지가 쓰는 `Query` 계약도 그대로다.
- 2.1.354에서 Opus 5.6(`claude-opus-5-6`)과 Sonnet 5.6(`claude-sonnet-5-6`)이 생겼고 `opus`, `sonnet` 별칭이 이 두 모델로 바뀌었다. 공식 문서(2026-12-22 조회) 기준 둘 다 1M, 최대 출력 128K, thinking 항상 켜짐, API 기본 추론 수준 `medium`이다. 단가는 Opus 5.6 $4/$20, Sonnet 5.6 $2/$10, 캐시 읽기 0.05배로 5.5와 같다.
- 새 브리지로 조회한 실제 목록은 14개(Opus 5.6, Sonnet 5.6 추가)이고 이 계정의 기본은 아직 Opus 5.5다. 변경 이력상 Enterprise 요금제는 관리자가 켜기 전까지 기본을 5.5로 둔다. 수정 전 두 모델이 200K로 표시돼 `claudeContextWindow`의 1M 판정에 넣었다.
- 실제 턴(추론 `low`, Bash 두 번 사이 설명 요청)에서 Opus 5.6과 Sonnet 5.6은 도구 사이 설명을 Opus 5.5처럼 진행 알림 `thinking` 블록으로 보냈고, 수정 전 브리지는 이를 추론으로 표시했다. Sonnet 5.5는 같은 요청에서 일반 `text`로 보내 기존 판정이 맞았다. `PROGRESS_UPDATE_MODEL`에 두 5.6 모델을 넣었고, 수정 후 Opus 5.6 설명이 답변 글로 나오는 것을 확인했다.
- 예비 목록의 `claude:opus`, `claude:sonnet` 표시명을 Opus 5.6, Sonnet 5.6으로, 단가 표에 `claude-opus-5-6`과 두 5.6 모델의 캐시 읽기 0.05배를 넣었다. Sonnet 5.6의 입력과 출력 단가는 기존 `claude-sonnet-5` 줄이 맡는다.
- 안전장치 대체 카드는 모델과 관계없이 Opus 5로 보내므로 그대로 둔다. 공식 서버 대체는 Opus 5.6 거절을 Opus 5.5, Opus 5, Opus 4.8로 재시도할 수 있으나, 번들 CLI가 5.6 거절 때 어느 모델로 바꾸는지는 실행 파일이 바이트코드라 확인하지 못했다. 컴퓨터 사용 화면 크기는 기존 판정(5 이상 고해상도)이 5.6에 그대로 적용된다.
- 변경 이력상 Sonnet 5.6은 `CLAUDE_CODE_EXTRA_BODY`로 thinking을 끄면 오류가 난다. 브리지는 이 값을 쓰지 않는다. 5.6 모델의 CLI 기본 추론 수준이 `medium`으로 바뀌었지만 DevezVibe는 선택한 추론 수준을 매번 보내므로 화면 기본값(`high`)은 그대로다.
- 설치된 `claude`도 2.1.354로 올려 번들과 같다.
- 검증: 브리지 자체 검사, Rust 전체 1,827개 통과와 41개 기본 제외, 실제 `live_claude_auto_permission_mode`와 `live_claude_released_session_restores_saved_turn` 통과. Opus 5.6에 붙는 advisor 조합, 실제 차단 대체 전환, Sonnet 5.6의 질문 흐름은 확인하지 않았다.

### 2026-12-19 SDK 0.3.353(Claude Code 2.1.353) 상향, 브리지 코드 변경 없음

- 0.3.352에서 0.3.353까지 `sdk.d.ts` 차이는 샌드박스 네트워크·파일 규칙의 이름 변경(`allowRead`류와 `default`/`appliesTo`를 `covers`, `allow`, `ask`, `deny`와 `domain`/`access`로, 파일 시스템 `allow`/`deny`), `limits`, `TerminalReason`의 `conversation_ended` 추가와 주석 변경이다. `sdk-tools.d.ts`는 Artifact `origin`, TaskUpdate 출력 `openBlockers` 추가다. 브리지는 샌드박스 설정과 종료 사유를 쓰지 않는다.
- 이 세션은 처음에 0.3.346 기준으로 `api_retry.usage_limit` 대기 경고를 붙였으나, 위 0.3.351 기록대로 그 재시도는 `CLAUDE_CODE_RETRY_WATCHDOG_*`를 켜야만 오고 브리지는 켜지 않아 원격을 받은 뒤 뺐다.
- CHANGELOG 2.1.353 중 브리지 경로와 겹치는 것은 SDK가 답변 도중 대체 모델로 바뀌면 빈 결과를 돌려주던 문제, 대기 중 메시지나 백그라운드 보고가 멈춘 작업을 다시 시작하던 문제(텔레메트리 꺼짐 등), 메시지로 턴을 끊어도 Bash가 계속 돌던 문제, 하나를 거절하면 대기 중인 모든 도구를 거절한 것으로 전하던 문제, 자동 모드 안전 검사가 Opus 5에서 실패하던 문제의 수정이다. 모두 CLI 내부 수정이라 버전 상향으로 들어오며 재현하지 않았다. Anthropic API 신모델과 목록 단가 변경은 없고 Opus 4.1 폐기 경고만 추가됐다. 브리지로 조회한 실제 모델 목록 12개(기본 Opus 5.5)는 이전과 같다.
- 설치된 `claude`가 이미 2.1.353이라 번들과 같다.

### 2026-12-18 SDK 0.3.352(Claude Code 2.1.352) 상향, 브리지 코드 변경 없음, 1.11.85

- 0.3.351에서 0.3.352까지 `sdk.d.ts` 차이는 샌드박스 네트워크 요청 규칙(`allowRead`, `allowWrite`, `askRead`, `askWrite`, `denyRead`, `denyWrite`, `default`, `appliesTo`, `trustGitOverSsh`), `allowLocalPorts`, `tlsTerminate`의 `excludeDomains`, `onlyWhereNeeded`, `extraCaCertPaths`, 파일 시스템 `default`, 관리 설정 `pluginRedirects`, `/context` 항목의 `id`, `client_composed` 설명 보강(본문의 `/name`을 사용자가 입력한 것으로 보지 않음)과 주석 변경이다. `sdk-tools.d.ts`는 `ReportFindings`의 `branch`, `ExitPlanMode` 출력의 `reportsToCaller`, `ScheduleWakeup` 출력의 `endsTurnWhenAlone` 추가다. 브리지는 샌드박스 설정과 `client_composed`를 쓰지 않고, `/context` 항목과 위 도구 출력도 해석하지 않는다.
- CHANGELOG의 수정 가운데 브리지 경로와 겹치는 것은 SDK 세션 재개 때 이전 대화 유실(빈 메시지나 백그라운드 작업 보고 뒤), 시작된 명령이나 편집을 Esc로 멈추면 거절로 전달돼 같은 작업을 다시 하던 문제, SDK의 백그라운드 하위 에이전트가 명령이나 Monitor가 끝난 뒤 첫 턴이 끝날 때까지 재개되지 않던 문제, 멈춘 하위 에이전트가 거절로 오해해 이어가지 못하던 문제, 긴 세션 기록이 수 GB까지 커지던 문제다. 모두 CLI 내부 수정이라 버전 상향으로 들어오며 실제 재현은 하지 않았다. 한글 입력 때 `/` 메뉴가 닫히던 수정은 순정 TUI 입력창 문제라 DevezVibe 컴포저와 무관하다.
- 2.1.352에 Anthropic API 신모델은 없고, 새 브리지로 조회한 실제 모델 목록 12개(기본 Opus 5.5)도 이전과 같아 예비 목록과 단가 표는 그대로 둔다.
- 설치된 `claude`도 2.1.352로 올려 번들과 같다.
- 검증: 브리지 자체 검사, Rust 전체 1,792개 통과와 38개 기본 제외, 실제 `live_claude_auto_permission_mode`와 `live_claude_released_session_restores_saved_turn` 통과.

### 2026-12-17 SDK 0.3.351(Claude Code 2.1.351) 상향, 브리지 코드 변경 없음, 1.11.84

- 0.3.346에서 0.3.351까지 `sdk.d.ts` 차이는 API 재시도의 `usage_limit`, `get_task_output` 응답의 `task_id`, 되돌리기의 `skippedForFailedBackup`, `UserPromptSubmit` 훅 입력의 `attachments`, 관리 설정 `inferenceIdpOidc`와 `managedSettingsOverride` 추가, `registryPolicyFingerprint` 제거, 주석 변경이다. `sdk-tools.d.ts`는 `SendFeedback` 도구 제거와 Artifact 목록의 `search` 추가다. 브리지가 호출하거나 해석하는 항목은 없고 시작 실패 사유도 늘지 않았다.
- `usage_limit`는 CLI가 한도 초기화를 스스로 기다릴 때만 온다. 번들에는 `CLAUDE_CODE_RETRY_WATCHDOG_*` 환경 변수로만 보이고 브리지는 이를 켜지 않으므로, 한도 자동 재개는 브리지의 기존 방식이 맡는다(문자열 확인, 실제 한도 상황은 미확인).
- 2.1.347부터 SDK 앱에서는 `$`나 괄호가 든 읽기 전용 Bash 명령도 앱의 허가나 허용 규칙이 필요하다. 브리지는 자동 모드로 고정되어 분류기가 판단하므로 승인 카드가 새로 생기지 않는다.
- 2.1.347의 "자동 모드가 막은 작업 허용 요청"은 권한 요청의 `non_blocking`으로 표시된다. 브리지와 같은 옵션의 SDK 세션에서 시험용 차단 규칙으로 막아 본 결과, 턴이 끝난 뒤 약 54초 동안 `canUseTool` 호출이 없었다. 기존처럼 거절 알림만 나온다.
- CLI 안에서 바뀐 기본값: 동시 하위 에이전트 한도 20에서 64(메모리 4GB 이하는 32), 긴 `sleep` 명령 허용 후 백그라운드 전환, 사용자 조작 없는 자동 실행이 8번 이어지면 다음 프롬프트 제안 감소, `CLAUDE_CONFIG_DIR`을 정한 환경에서 `~/.claude` 지침 미적용.
- 함께 들어온 수정: 충돌 뒤 재개한 세션이 이미 실행했을 수 있는 명령을 다시 실행하던 문제, `forkSession()` 사본이 긴 메시지 앞의 대화를 잃던 문제. 두 경로 모두 브리지가 쓴다.
- 2.1.347에서 2.1.351까지 Anthropic API 신모델은 없고, 브리지로 조회한 실제 모델 목록 12개도 이전과 같다. 공식 요금표의 Fable 5.2, Opus 5.5, Sonnet 5.5 단가는 단가 표와 같다(검색 결과로 확인).
- 설치된 `claude`도 2.1.351로 올려 번들과 같다.
- 검증: 브리지 자체 검사, Rust 전체 1,792개 통과와 38개 기본 제외, 실제 `live_claude_auto_permission_mode`와 `live_claude_released_session_restores_saved_turn` 통과.

### 2026-12-13 SDK 0.3.346(Claude Code 2.1.346) 상향 — 미배포

- 0.3.337→0.3.346 `sdk.d.ts` 차이: `settingsDelivery`(`argv`/`initialize`), `askWhenAutoModeCannotCheck`와 권한 요청의 `autoModeUnchecked`, 거절 사유 `nobody_to_ask`, `TerminalReason`의 `five_hour_line_reached`, 훅 입력 `model`과 `context_window`, `update_settings`의 `projectConfig`, 초기화 응답 `resumes_deferred_tool`과 `settings_applied` 추가와 주석 변경이다. `sdk-tools.d.ts`는 `ClaudeDesign` 도구 제거와 Bash, Monitor 입력 `allowed_domains`, Read 출력 `notText` 추가다. 브리지는 제거된 도구, 종료 사유, 새 결과 필드를 해석하지 않는다.
- `settingsDelivery`를 정하지 않고 `pathToClaudeCodeExecutable`로 인라인 `settings`를 넘기면 프로세스마다 `CLAUDE_SDK_SETTINGS_ARGV_DEPRECATED` 경고가 한 번 난다(`sdk.mjs` 조건 확인). 브리지는 설치본이 번들보다 새로울 때 이 경로를 쓰고, 호스트는 연결 종료 안내에 브리지 stderr 마지막 20줄을 붙인다. 경고가 그 자리를 차지하지 않도록 기존 방식 그대로 `argv`를 명시했다. 넘기는 설정은 `outputStyle`, `enabledPlugins`뿐이다. 보조 조회 옵션에는 인라인 설정이 없다.
- 위 "자동 모드 검사 불가 승인" 절대로 `askWhenAutoModeCannotCheck`를 켜고 그 카드를 이번 호출 한정으로 바꿨다. 브리지 자체 검사와 Rust 계약 시험에 두 옵션을 추가했다.
- 2.1.339에 자동 모드 내장 안전 검사 종료 경고가 생겼다. 번들 문자열(`auto_mode_check_end_warning`)로만 확인했고 SDK 세션에 어떤 메시지로 오는지는 재현하지 않았다. 브리지는 `informational` 경고를 이미 화면 경고로 넘긴다.
- 2.1.341부터 `claude -p`는 다른 계정이나 API 키로 시작한 세션을 이어가기 전에 멈춘다(단계적 적용). 보안 기능이라 `CLAUDE_CODE_DISABLE_ACCOUNT_DIALOG`나 `--allow-account-switch`로 우회하지 않았다. DevezVibe에서 그런 세션을 재개할 때의 화면은 확인하지 않았다.
- 2.1.345부터 안전장치가 암호 해독으로 판단한 메시지는 Fable 5.2에서 5.1로, Opus 5.5에서 Opus 5로 자동 전환된다. 두 모델 모두 단가 표에 있다. 2.1.338~2.1.346에 Anthropic API 신모델과 목록 단가 변경은 없고, 브리지로 조회한 실제 모델 목록 12개는 예비 목록과 맞는다.
- 설치된 `claude`도 2.1.346으로 올려 번들과 같아졌으므로 지금은 번들 CLI를 쓴다. 이 저장소의 `npm/node_modules`는 0.3.332로 남아 있어 이번에 다시 설치했다.
- 검증: 브리지 자체 검사, Rust 전체 1,780개 통과와 27개 기본 제외, 실제 `live_claude_auto_permission_mode`와 `live_claude_released_session_restores_saved_turn` 통과. 실제 자동 모드 검사 불가 카드, 설치본이 번들보다 새로울 때의 경로, 다른 계정 세션 재개는 확인하지 않았다.

### 2026-12-05 SDK 0.3.337(Claude Code 2.1.337) 상향 — 1.11.53

- 2.1.337부터 `claude -p`·SDK 실행은 자동 모드가 작업을 검사하지 못하면(`auto_mode_unchecked`) `is_error: true`로 끝난다. 대화형 세션이 끊기지 않도록 세션 기동 env에 `CLAUDE_CODE_DISABLE_UNCHECKED_ACTIONS_ERROR=1`을 넣어 해당 작업만 거절하던 기존 동작을 유지했다. 도구 없는 보조 조회 옵션에는 넣지 않았다.
- 시작 실패 사유 `resume_target_not_found`·`consumer_terms_review_in_terminal`·`consumer_terms_accept_on_web`·`org_signin_ended`가 추가돼 한국어 안내를 넣었다. 브리지 자체 검사가 SDK 사유 목록 전체의 안내를 요구한다.
- `mcpServersDelivery` 기본값이 `argv`→`initialize`로 바뀌었다. 번들 CLI 또는 더 새 설치본만 쓰므로(2.1.326 이상 요구) 영향 없음. Interrupt 훅, 한도 `utilization_precise`, 작업 종료 사유 `unfinished_at_resume`, 권한 분류 `config`, `modelPricing` 캐시 키 분리는 브리지가 쓰지 않는다.
- 2.1.333~2.1.337에 Anthropic API 신모델·목록 단가 변경은 없다. Haiku 5.5 장문 구간 단가 키는 이미 비용 미추정으로 처리 중이다.
- 검증: 브리지 자체 검사, Rust 전체 1,740개 통과·27개 기본 제외, 실제 `live_claude_auto_permission_mode` 통과. 실제 자동 모드 검사 불가 상황은 재현하지 않았다.

### 2026-11-30 SDK 0.3.332(Claude Code 2.1.332) 상향 — 미배포

- `Query.setPermissionMode`가 `void` 대신 실제 적용된 모드(`{ mode }`, 없으면 `undefined`)를 돌려준다. 번들 CLI는 다른 권한 모드 요청에 밀린 경우 등 요청과 다른 모드를 답할 수 있다. 브리지 `applyPermissionMode`가 응답 모드를 기록하고 `auto`가 아니면 거절과 같이 실패시키도록 고치고 자체 검사를 추가했다.
- 2.1.332부터 기능 플래그를 못 받는 환경에서 Opus 4.8 이상은 SDK의 턴 중 메시지를 사용자 말로 본다(변경 이력). 브리지가 직접 넣는 한도 초기화 재개 문구에 `isSynthetic: true`를 붙였다. 추가 입력(`origin: human`)과 유휴 `/clear`는 사용자 입력이라 그대로다.
- 시작 실패 사유 `sideload_flags_disabled` 안내를 추가했다. `PreSkillShellCommand` 훅, `mcp_call`의 `soft_error_result`, 설정 `downloadsMirrorUrl`·`registryPolicyFingerprint`, Artifact 목록 `listedKind`는 브리지가 쓰지 않는다.
- 2.1.331·2.1.332 변경 이력에 Anthropic API 신모델·단가 변경은 없다(클라우드 제공자 별칭만 Sonnet 5.5로 이동).
- 검증: 브리지 자체 검사, Rust 전체 1,713개 통과·27개 기본 제외, 실제 `live_claude_auto_permission_mode` 통과(2.1.332가 `auto`를 응답). CLI는 `isSynthetic` 입력을 숨김 메타 메시지(`isMeta`)로 받지만, SDK 단독 실측에서 첫 턴 뒤 보낸 합성 메시지에도 모델이 답해 재개가 막히지 않음을 확인했다. 실제 한도 초기화 재개와 실시간 모델 목록은 확인하지 않았다.

### 2026-11-23 SDK 0.3.330(Claude Code 2.1.330) 상향 — 미배포

- 0.3.329→0.3.330 `sdk.d.ts` 차이는 메시지 출처 `subkind`의 `external-event` 추가와 주석 변경, `sdk-tools.d.ts`는 도구 입력 `maxAgeMs` 추가뿐이다. 브리지는 출처 `subkind`를 해석하지 않아 코드 변경이 없다.
- 0.3.325 이후 생긴 `mcpServersDelivery` 미지정 경고는 외부 CLI 실행이면서 SDK 내장이 아닌 MCP 서버를 넘길 때만 난다(`sdk.mjs` 조건 확인). 브리지는 `createSdkMcpServer` Computer 서버만 넘겨 해당 없다.
- 2.1.330 변경 이력에 신모델·단가 변경은 없다. 번들 CLI로 압축 직후 멈춤, WebFetch 멈춤, 동시 저장 시 사용자 설정 유실, 마지막 메시지 시각 오류 때 `--resume` 실패, 중지된 백그라운드 에이전트 대기 수정이 들어온다.
- 검증: 브리지 자체 검사, Rust 전체 1,691개 통과·27개 기본 제외, `git diff --check` 통과. 실제 대화와 실시간 모델 목록은 확인하지 않았다.

### 2026-11-20 SDK 0.3.329(Claude Code 2.1.329) 상향 — 1.11.22 배포

- 0.3.327→0.3.329 `sdk.d.ts` 차이: 호스트 전용 설정 `workingDirectoriesExclude`, 훅 `onFailure`, 데스크톱 전용 `desktopMcpServersListScope`, `SpawnedProcess.signalCode`, 대기 예비 프로세스 claim 거부 조건(프로젝트 설정의 `env`·`model`·`fallbackModel`·`.claude/agents`) 추가와 주석 변경이다. 브리지는 `startup()` 직후 바로 `query`해 claim 경로가 아니고 새 필드도 쓰지 않아 코드 변경이 없다.
- 번들 CLI로 들어오는 수정: 자동 압축이 예전 시스템 프롬프트를 재사용하던 문제, 재시도 응답 토큰 이중 계산, SDK 중단 뒤 백그라운드 에이전트가 실행 중이라고 말하던 문제, 긴 SDK 세션 메모리, `~/.claude.json` 초기화, `application/octet-stream` 파일의 .bin 저장.
- Code Mode(`CLAUDE_CODE_EXPERIMENTAL_CODE_MODE`)는 번들 CLI의 허용 판정이 진입점 `cli`·대화형만 받는다. SDK는 진입점 `sdk-ts`·비대화형이라 환경변수를 넘겨도 켜지지 않는다.
- 번들 CLI 실시간 모델 목록 12개는 그대로이고 새 모델은 없다.
- 검증: 브리지 자체 검사, Rust 전체 1,690개 통과·27개 기본 제외. 실제 대화 턴은 확인하지 않았다.

### 2026-11-18 SDK 0.3.327(Claude Code 2.1.327) 상향 — 미배포

- 0.3.325→0.3.327 `sdk.d.ts` 차이: `mcpServersDelivery`(`argv`/`initialize`)와 초기화 요청의 `mcpServers`·`mcp_servers_applied`, 시작 실패 사유 `initialize_fields_not_delivered`, `task_started.prompt` 설명(재개된 하위 에이전트 실행에는 없음), `BUILTIN_TOOL_NAMES`의 `ProposeGoal`→`SetGoal`, `modelUsage`·`total_cost_usd`에 과금되는 자동 모드 분류기 호출과 중단된 호출 포함, 설정 주석 변경이다.
- 시작 실패 안내 표가 자체 검사로 모든 사유를 요구해 `initialize_fields_not_delivered` 안내를 추가했다.
- `mcpServersDelivery` 미설정 경고(`CLAUDE_SDK_MCP_SERVERS_ARGV_DEPRECATED`)는 외부 실행 파일을 쓰면서 프로세스 전송 MCP 서버(stdio·SSE·HTTP)를 넘길 때만 난다. 브리지는 `createSdkMcpServer` 서버만 넘겨 해당 없음을 번들 코드 조건(`Object.keys(qm).length>0`)으로 확인했다. 앞으로 stdio·HTTP 서버를 `mcpServers`로 넘기면 이 옵션을 정해야 한다.
- 브리지는 `task_started.prompt`·`ProposeGoal`을 쓰지 않는다. 비용 표시는 브리지의 `modelUsage` 합계를 쓰므로 API 키 사용자는 분류기 토큰만큼 합계가 늘 수 있다(구독 요금제는 제외). 실제 값은 확인하지 않았다.
- 번들 CLI 실시간 모델 목록 12개는 예비 목록·1M 판정과 맞다. 새 Claude 모델은 없다.
- 검증: 브리지 자체 검사, Rust 전체 1,682개 통과·27개 기본 제외, `git diff --check` 통과. 실제 대화 턴은 확인하지 않았다.

### 2026-11-16 SDK 0.3.325(Claude Code 2.1.325) 상향 — 미배포

- 0.3.319→0.3.325 `sdk.d.ts` 차이는 세션 보관(`archiveSession`·`archived`), `matchDeniedModels`, `reloadPlugins({ refuseIfBusy })`, 결과 오류의 `invalid_config_file`, 시작 실패 사유 `managed_settings_not_delivered` 추가와 주석 변경이다. 브리지가 쓰는 메서드·메시지 형태는 그대로다.
- 시작 실패 사유는 자체 검사가 모든 값의 안내를 요구하므로 `managed_settings_not_delivered` 안내를 추가했다. 브리지는 `managedSettings`를 넘기지 않아 실제로 나올 경로는 없다.
- 2.1.325부터 `applyFlagSettings`가 설정 층을 버릴 값이면 거부한다. 브리지는 추론 수준·ultracode만 넘기고 `await`하므로 거부되면 턴 오류로 보인다.
- Fable 5.2(`claude-fable-5-2`, 1M 기본, $8/$40, 캐시 읽기 $0.20)의 선택·진행 알림·예비 목록은 1.11.11에 이미 들어갔다. 그래도 실시간 목록이 200K로 보이고 단가 표가 `claude-fable-5`의 $10/$50으로 계산해, 브리지 1M 판정과 단가 표에 5.2를 넣었다. 수정 후 실시간 목록에서 1M을 확인했다.
- 검증: 브리지 자체 검사, Rust 전체 1,678개 통과·26개 기본 제외, `git diff --check` 통과. 실제 Fable 5.2 대화와 진행 알림 출력은 확인하지 않았다.

### 2026-09-10 사용량 한도 자동 재개 — 1.8.22 배포

- 대화형 CLI의 자동 재개는 SDK 실행에는 적용되지 않아 브리지에서 처리한다. 설치된 SDK 0.3.267의 `SDKRateLimitInfo`와 `SDKAssistantMessageError`를 대조했다. 현재 턴의 주 에이전트가 `rate_limit` 오류로 실패하고, 구독 한도 `rejected`와 앞으로 24시간 이내인 `resetsAt`이 함께 확인될 때만 대기한다. 일반 API 오류·사용량 경고·추가 과금 사용 중·초기화 시각 누락에는 예약하지 않는다.
- 기존 query와 턴을 유지하고 초기화 시각 1초 뒤 고정된 이어가기 메시지를 한 번 넣는다. 원래 요청·이미지를 재전송하지 않으며 모델·추론 강도·역할 도구 제한·권한 확인을 그대로 사용한다. 반복 한도는 최대 세 번까지 자동 재개한다.
- 2026-11-19: Monitor 이벤트처럼 init 뒤 첫 응답 프레임에서 열리는 자동 턴은, 그 전에 온 `rate_limit_event`가 버려져 재개 대기를 하지 못했다. 턴이 없을 때 온 한도 정보를 세션에 보관했다가 입력 없는 자동 턴이 이어받게 했다. 자체 검사에 init → 한도 → 실패 결과 순서를 추가했다. 실제 SDK에서 한도 이벤트가 첫 응답보다 먼저 오는지는 확인하지 못했다.
- 같은 날 Goal Runner 야간 실행 뒤 "진행 중인 작업 없음" 답이 수십 줄 쌓였다는 보고가 있었으나 원인은 미확인이다. 재개 문구는 초기화 시각마다 많아야 한 번 들어가므로 이 경로만으로는 설명되지 않는다. 상시 Monitor·작업 알림마다 열리는 자동 턴이 유력 후보이며, 보고된 세션 기록에서 각 답 앞의 입력을 확인해야 한다. 재개 횟수를 요청 단위로 묶는 수정은 증상을 막지 못하고 긴 무인 실행만 멈추게 해 되돌렸다.
- 화면에 대기 시간을 표시한다. Esc·Ctrl+C·새 요청·세션 전환·연결 종료가 예약을 취소한다. 30분 넘는 절전 중 초기화되면 직접 요청을 보내야 한다. 프로세스 재시작 시 예약은 복원하지 않는다. Codex에는 적용하지 않는다.
- 검증: 브리지 자체 검사에서 SDK 이벤트 재생·실제 1초 타이머·중복 콜백·취소·새 요청·세션 종료·잘못된 초기화 시각·일반 오류·성공 결과·반복 제한·장기 절전을 확인했다. Rust 전체 검사 1,294개 통과·14개 기본 제외이며, 대기 표시와 Esc 취소 상태 검사를 포함한다. `git diff --check`도 통과했다. 첫 전체 검사 빌드는 임시 개체 파일 잠금으로 실패했고 재실행은 통과했다. 실제 계정 한도 소진·초기화 및 실제 터미널 화면 검증은 하지 않았다. 사용자 승인 후 1.8.22로 공개 배포하고 패키지·설치본 해시와 관리 실행 버전을 확인했다.

### 2026-09-10 SDK 0.3.267 반영 및 검수 — 미배포

- 사용자 승인 범위 중 SDK 상향과 사용량 조회 최적화를 반영했다. npm 의존성·잠금 파일·Windows 네이티브 번들은 모두 `0.3.267`이다. 제품 버전은 `1.8.17`을 유지하며, 잠금 파일에 남아 있던 `1.8.16`만 현재 제품 선언과 일치시켰다. 설치 스크립트는 실행하지 않았다.
- 브리지 `safeUsage()`는 `{ skipBehaviors: true }`를 전달한다. 요금제·사용 한도 응답은 그대로 유지하고 실패 시 기존처럼 `null`을 반환한다. 최근 대화 기록 스캔 결과인 `behaviors`는 제품 표시에서 사용하지 않는다.
- 자체 검사에 옵션 전달, 정상 응답 보존, 조회 실패 복구를 추가했다. Rust의 기존 SDK 버전 기대값 두 곳도 갱신했다. 독립 검수에서 제품 결함을 발견하지 않았고 검수자도 브리지 자체 검사를 실행해 통과했다.
- 실제 번들 검사: `claudePath`를 생략한 브리지에서 임시 작업 폴더를 사용했다. 번들 실행 버전은 `2.1.267`, SHA-256은 `23DDE2A47CF1D7D9C4A2D96D21FA80EA9BFC872DFDE0EE06E9982D2908603350`이며 manifest와 일치했다. 모델 조회·세션 시작·사용량 응답(`behaviors: null`)·기본 대화·기록 조회·종료 후 재개·시작 직후 중단·후속 대화가 통과했다. 중단 완료는 해당 실행에서 95 ms였다.
- 실제 `live_claude_auto_permission_mode`도 통과해 과거 bypass 요청과 재개에서도 기존 자동 모드를 유지함을 확인했다. Haiku를 사용한 첫 별도 실행은 기존 자동 승인 정책 미지원으로 거절됐고, 정책을 바꾸지 않고 기본 모델로 대화 흐름을 확인했다.
- 최종 통합 일반 시험은 1,276개 통과·13개 기본 제외이며, 제외된 실제 제공자 검사 중 Codex 10개와 Claude 1개를 별도 실행해 모두 통과했다. 별도 터미널 화면 검사 2개는 실행하지 않았다. Release 빌드와 `git diff --check`도 통과했다.
- 임시 재현 스크립트: `%TEMP%/dvz-claude-267-live.mjs`. 사용자 기존 세션은 변경하지 않았다. 대규모 기록 복원·프롬프트 캐시 내부 동작·다른 운영체제 실행과 사용량 조회 성능 수치는 이번 검증 범위에 포함하지 않았다.
- 배포 대기 노트에 반영했고 커밋·푸시·공개 배포는 수행하지 않았다. 아래 표는 구현 전 조사 당시의 판단 기록이다.

### 2026-09-10 최신 기능 점검 — 구현 전

- 기준 소스: `main`의 `c74b0f1`, Devez Vibe 1.8.17. `git pull --ff-only`로 갱신했고 시작 시 로컬 변경은 없었다.
- npm 최신 SDK는 `0.3.267`, Claude Code는 `2.1.267`이다. 설치된 CLI도 `2.1.267`이지만 프로젝트 의존성과 로컬 SDK는 `0.3.260`이다. 최신 SDK는 임시 폴더에 받아 `sdk.d.ts`를 대조했다. 이번 작업은 점검이며 의존성·제품 코드는 변경하지 않았다.
- 공식 근거: [Claude Code 변경 이력](https://code.claude.com/docs/en/changelog), [공식 저장소 변경 이력](https://github.com/anthropics/claude-code/blob/main/CHANGELOG.md), npm 패키지의 타입 정의. 공개 변경 기록이 있는 2.1.261·263·265·266·267을 2.1.260 이후 범위로 확인했다.

| 항목 | 판단 | 현재 구현과 필요한 조치 |
| --- | --- | --- |
| SDK 0.3.267 상향 | 적용 권장 | 2.1.261의 시작 직후 interrupt 무시, 2.1.265의 SDK 세션 종료 중 인증 갱신·턴 사이 작업 디렉터리 유지, 2.1.267의 5 MB 이상 대화 복원·도구/시스템 프롬프트 캐시 안정성 수정이 포함된다. 더 최신인 설치 `.exe`를 우선하는 기존 경로가 있어 일부 CLI 수정은 이미 적용될 수 있으나, 모든 설치 환경을 보장하려면 SDK 고정 버전도 올려야 한다. 실제 실행 중인 사용자 세션의 CLI 선택은 이번에 확인하지 않았다. |
| 사용량 조회의 `skipBehaviors` | 적용 권장 | `safeUsage()`가 세션 시작·결과 처리·계정 조회에서 인자 없이 호출한다. 새 `{ skipBehaviors: true }`는 최근 7일간 transcript 스캔을 생략한다. 제품 사용량 표시는 요금제·제한 데이터를 사용하므로 SDK 상향과 함께 적용할 후보이며, 조회 시간 감소량은 미측정이다. |
| `maxEffortLevel` | 조건부 검증 필요 | 최상위·모델별 추론 상한이 추가됐다. 현재 카탈로그는 `supportedEffortLevels`를 사용하고 세션의 effort는 요청값으로 보관한다. 제한된 계정/설정에서 실제 적용 수준과 UI가 일치하는지 확인해야 하며, 불일치는 아직 재현하지 않았다. |
| 재시도 원인과 대기 시간 | 선택 개선 | 새 `api_retry.no_response`에는 응답 헤더 대기·다음 재시도 대기 시간이 있다. 브리지는 현재 재시도 횟수만 표시하므로 장시간 무응답 이유를 보여 주려면 표시를 확장해야 한다. |
| 명령 출력 상한 설정 | SDK 갱신으로 활용 가능 | `bashOutputMaxChars`, `taskOutputMaxChars`가 추가됐다. 기존 Claude 설정 전달을 이용할 수 있으며 별도 Devez 설정 화면은 필수가 아니다. |
| 출력 스타일 재조회·플러그인 초기화 최적화 | 선택 기능 | `reloadOutputStyles()`, `pluginDelivery`, MCP handshake 캐시가 추가됐으나 기존 Query 호출을 깨는 필수 인자는 없다. 해당 관리 UI나 시작 시간 최적화가 필요할 때 도입한다. |
| 원격 제어·웹·VS Code 전용 화면 | 직접 적용 대상 아님 | Devez의 독립 터미널 UI에 자동으로 들어오는 기능과 구분한다. |

- 확인: 현재 0.3.260 기반 브리지 자체 검사 통과. Rust 일반 시험 1,268개 통과, 13개 제외. 최신 0.3.267로 의존성을 교체한 브리지·실제 모델 턴·시작/재개/중단 검증은 하지 않았다.
- 후속 순서: SDK 상향과 사용량 조회 최적화 → 상한 설정과 실제 모델 수준 대조 → 시작/재개/중단·도구·질문 검증. 점검만으로 배포 가능 판정을 내리지 않는다.

### 자동 승인 모드 고정

- 사용자 지시에 따라 Claude는 `auto`로 고정한다. 기존 `bypassPermissions` 우선 시도와 대체 모드 분기를 제거했고, `allowDangerouslySkipPermissions`도 설정하지 않는다.
- 초기화는 도구를 실행하지 않는 `default`에서 시작한 뒤 SDK의 `setPermissionMode("auto")` 성공을 확인하고 세션을 공개한다. 자동 모드가 정책상 거절되면 다른 모드로 몰래 전환하지 않고 오류를 반환한다.
- 새 대화와 재개 요청은 과거에 저장된 모드와 관계없이 자동 모드를 사용한다. 고정 모드 표시 및 `/status`도 자동 승인 검토로 맞췄다.
- 브리지 자체 검사와 실제 SDK 세션 시작·재개 후 `session/permissionMode` 응답의 `auto`를 확인했다. 지원하지 않는 모델이나 조직에서 자동 모드를 거절하는 경우는 우회하지 않는다.

| 날짜 | 확인 SDK / Claude Code 버전 | 결과 | 비고 |
| --- | --- | --- | --- |
| 2026-10-07 | 0.3.292 / 2.1.292 | 버전 상향·신모델 반영 | 0.3.283 → 0.3.292. `sdk.d.ts`에서 브리지가 쓰는 `Query` 계약은 그대로이고, 새 기동 실패 사유 `provider_not_allowed`가 자체 검사의 안내 누락으로 잡혀 안내를 추가했다. `sonnet` 별칭이 Sonnet 5.5(`claude-sonnet-5-5`, $2/$10, 캐시 읽기 0.1배)로, `fable`이 Fable 5.1로 해석되므로 예비 목록의 Sonnet 표시명을 Sonnet 5.5로, Fable 5 항목 id를 `claude:claude-fable-5`로 바꿨다. 2.1.288부터 SDK 세션의 백그라운드 Bash·PowerShell 명령은 기본 30분(`timeout` 지정 시 최대 2시간) 뒤 중지된다. 터미널 CLI에는 제한이 없어 "Claude가 띄운 서버가 30분 뒤 꺼짐" 증상은 이 정책부터 본다. 도구 설명에 한도가 적혀 있어도 기간을 말하지 않은 "서버 띄워 둬" 요청에는 `timeout`을 넣지 않아, Claude 지침에 오래 켜 둘 명령은 `timeout`을 지정하라는 줄을 둔다. 브리지는 추가 입력에 우선순위 `now`를 쓰지 않아 `detachedToolCall` 경로가 생기지 않는다. `parent_task_id`(task_started·background_tasks_changed)로 하위 에이전트가 띄운 작업을 부모 행 아래 `depth`로 들여 보내고, 부모가 끝나면 최상위로 올린다. 하위 에이전트 메시지의 `agent_id`는 그 작업의 task_id라 행 찾기 보조로 쓴다. 하위 에이전트가 띄운 백그라운드 명령이 끝나면 SDK가 그 에이전트를 같은 task_id·새 `run_id`로 다시 실행하므로, 끝난 에이전트 행이 잠깐 다시 보이는 것은 정상이다. `get_task_output`은 미적용. 0.3.288~0.3.290은 종료 시 마지막 메시지 유실 회귀가 있어 고정하지 않는다. |
| 2026-09-23 | 0.3.280 / 2.1.280 | 버전 상향·신모델 반영 | 0.3.276 → 0.3.280. `sdk.d.ts` 차이는 `readMcpResource`·`thinkingDisplay: highlights`·`updateSettings(userSettings)` 추가와 사용량 행 `severity`·`is_active` 필수화뿐이고 브리지 사용처는 없다. 실제 `model/list`에서 `opus[1m]`이 `Opus 5.5`(기본)로 확인돼 예비 목록 표시명과 단가($4/$20, 캐시 읽기 0.05배)를 반영했다. `claude-opus-5-5`는 `claude-opus-5` 접두 일치보다 먼저 두어야 한다. 사용자 지시로 Opus 4.8을 목록에서 제거했다. 순정 CLI의 차단 대체 모델은 `opus5`(번들 내 `XS="opus5"`, `getRefusalFallbackOpusModel`)라서 브리지가 `claude-opus-5` 행을 `hidden: true`로 합성하고, 호스트는 이를 `/model`에서 숨긴 채 차단 전환 대상으로만 쓴다. 실제 대화 턴 검증은 하지 않았다. |
| 2026-09-18 | 0.3.276 | 버전 상향·기능 반영 | 0.3.273 → 0.3.276. `sdk.d.ts` 차이는 추가뿐이고 제거된 `Query` 메서드·필드는 없다. 결과의 `startup_failure_reason`을 사유별 한국어 안내로 바꿔 오류 앞줄에 붙이고, 자체 검사에서 설치 SDK의 사유 목록과 대조해 누락을 잡는다. `McpServerStatus.source`는 MCP 상세의 출처 줄로 표시한다. `projectConfigRoot`는 워크트리 설정 루트 지정용이라 현재 쓰지 않는다. |
| 2026-09-16 | 0.3.273 / 2.1.273 | 버전 상향 | 0.3.267 → 0.3.273. 브리지가 쓰는 `Query` 계약은 그대로다. 번들 CLI로 들어오는 수정: 서브에이전트·백그라운드 에이전트가 토큰 사용량이나 모델 id 없는 응답에서 실패로 잘못 보고되던 문제, MCP `list_changed` 반복 알림의 CPU 폭증, 프롬프트 캐시 손실, `ANTHROPIC_BASE_URL` 400 회귀. 컨텍스트 미터 2배 계산 수정은 제품이 자체 사용량 합산으로 표시하므로 자동 압축 시점에만 영향이다. 새 오류값 `verification_required`는 브리지에서 계정 확인 안내로 처리한다. `omitClaudeMd`, `reloadPlugins(holdOnCacheImpact)`, `usage_report`, context 행의 `kind`는 쓰는 경로가 없어 미적용. 실제 모델 실행 검증은 하지 않았다. |
| 2026-08-13 | 0.3.231 / 2.1.231 | 버전 상향 | 0.3.223 → 0.3.231. 브리지가 쓰는 `Query` 메서드 계약은 그대로다. 신규 타입(`OnElicitation`/`OnUserDialog`의 `requestId`·null 반환, `terminal_slash_commands`, `policyHelpers`, `dialogExpiry`, `crossSessionInbound`, plugin `command` 소스, AWS sigv4 정책)은 모두 Devez Vibe가 쓰지 않는 경로라 미적용. 상향으로 들어오는 수정: 공백뿐인 메시지의 400, Windows 확장 길이·UNC 경로 처리, 좁은 터미널·비문자열 도구 인자 크래시, `/model` 이후 이전 모델 되돌아감, 스트리밍 중 응답 일부 소실·중복. `set_model` 중간 전환은 Devez Vibe가 모델을 turn 시작에만 적용하는 설계라 미적용(steer는 진행 중 turn에 합류). |
