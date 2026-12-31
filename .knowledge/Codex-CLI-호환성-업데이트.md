# Codex CLI 호환성 업데이트 절차

이 문서의 날짜별 '최신'·'미배포'는 당시 점검 결과다. 2026-09-10 추가 인증·MCP 처리와 Claude SDK 변경의 후속 배포는 [배포 기록](배포-버전-갱신.md)의 1.8.18 절에 있다. 이전 제외 항목을 새로운 사용자 요청 없이 다시 구현 대상으로 잡지 않는다.

현재 소스 대조에는 [src/app_server.rs](../src/app_server.rs), [src/backend.rs](../src/backend.rs), [호환성 검사 스크립트](../scripts/check-codex-compatibility.mjs)를 사용한다. 이번 문서 점검은 설치 CLI·공식 최신 버전·서버 상태의 재조회가 아니다.

## 목적

DevezCLI는 공식 `codex app-server`를 사용하는 독립 UI다. Codex CLI가 업데이트되면
프로토콜·모델 카탈로그·이벤트 변화가 DevezCLI에 영향을 주는지 확인하고, 필요할 때만
코드를 최신화한다.

자동 CI 감시는 사용하지 않는다. 유지보수자는 대화에서 다음처럼 지시한다.

```text
최신 Codex CLI 확인해서 DevezCLI에 반영해
Codex 업데이트 영향 확인해
Codex 0.x.y 기준으로 호환성 업데이트해
```

## 작업 순서

1. 현재 설치 버전과 npm 최신 버전을 확인한다.

   ```powershell
   codex --version
   npm view @openai/codex version
   ```

2. 최신 Codex의 공개 변경 사항과 app-server 스키마를 확인한다.

   ```powershell
   codex app-server generate-ts --experimental --out <임시-폴더>
   ```

   최신 버전이 설치되지 않았다면 `npm exec --yes --package=@openai/codex@<버전> -- codex`
   로 실행한다.

3. DevezCLI에서 영향을 받을 지점을 대조한다.

   - JSON-RPC 연결·초기화: `src/app_server.rs`
   - 스레드·모델·승인 요청: `src/main.rs`
   - 이벤트 해석과 UI 상태: `src/state.rs`
   - Plugin·MCP·Marketplace: `src/integrations.rs`
   - 세션 재개 형식: `src/rollout.rs`

4. 영향이 없으면 확인한 Codex 버전과 판단 근거를 이 문서의 `확인 기록`에 추가한다.
   영향이 있으면 필요한 코드를 수정하고 관련 테스트를 추가한다.

5. 다음을 검증한다.

   ```powershell
   cargo test
   ```

   가능하면 실제 최신 Codex로 `initialize`, 모델 목록 조회, 새 스레드 시작을 확인한다.

6. 변경 사항과 검증 결과를 사용자에게 간단히 보고한다. 이 문서의 확인 기록도 갱신한다.

## 신모델 반영

- 실제 실행 경로와 버전을 먼저 확인하고 CLI 갱신만으로 모델 목록이 나타나는지 확인한다. 다른 설치 경로나 실행 인자가 지정된 환경에서 `PATH`의 명령만 바꾸고 적용됐다고 단정하지 않는다. 목록 형식이 그대로라면 Devez Vibe 배포는 필요 없다.
- 비용 표시는 별도이므로 `.knowledge/토큰사용량-단가-갱신.md` 절차에 따라 구체적인 티어를 일반 계열보다 먼저 배치한다.
- 짧은 모델 검색어가 필요하면 모델 별칭을, 새 계열의 시각 구분이 필요하면 렌더러 색상을 함께 갱신한다.
- `thread/fork`의 모델은 최상위 `model`, 추론 수준은 `config.model_reasoning_effort`로 전달한다. `effort`는 `turn/start` 필드이며 분기 입력에서는 무시될 수 있으므로, 부모의 현재 추론 수준을 분기 기본값으로 유지하려면 `config`를 함께 보내고 응답의 `reasoningEffort`를 확인한다.
- 릴리스 노트의 기능 항목뿐 아니라 기본값 변경도 확인한다. 선택 활성화로 바뀐 도구는 app-server 실행 설정에서 명시적으로 켜지 않으면 UI 기능이 조용히 사라질 수 있다.

## 판단 기준

- **반영 필요**: DevezCLI가 호출하는 메서드·보내는 파라미터·해석하는 이벤트·모델 목록
  형식이 변경됨.
- **반영 불필요**: UI가 사용하지 않는 새 기능이 추가됐거나 기존 동작이 호환됨.
- **주의 필요**: app-server 스키마는 바뀌지 않았지만 Codex CLI의 사용자 경험·명령 의미가
  달라져 DevezCLI의 Codex 정렬 목표에 영향을 줌.
- 0.175.0부터 `codex exec` 같은 하위 명령의 `-c`/`--config`는 legacy 키만 받고 목록 밖 키는 실행 전에 거절한다. 0.178.0(#67348)부터 `app-server`도 같은 검사를 하며, 키 하나만 목록 밖이어도 종료 코드 1로 끝나 Codex 연결 전체가 실패한다. `app-server`나 `codex exec`에 새 `-c` 키를 넣기 전에 그 버전의 `codex-rs/utils/cli/src/legacy_fields.rs`에 있는지 확인한다. 이 목록은 고정되어 새 설정 키가 추가되지 않으므로, 목록 밖의 키는 스레드 요청의 `config`나 `config.toml`로 넘길 수 있는지 먼저 본다.
- 0.176.0부터 `request_user_input`은 `message_user` 네임스페이스로 옮겨져 도구 검색이나 Code Mode `exec`로만 실린다. 그대로 두면 모델이 바로 보이는 `request_user_input_async`를 써서 질문 RPC 대기가 사라지므로, app-server 실행에 `features.code_mode.direct_only_tool_namespaces=['message_user']`를 넘긴다(`apply_question_tool_direct_override`, 사용자 설정에 같은 키가 있으면 존중). 이 키는 0.147.0부터 있다. 질문 도구 노출이 바뀌는 버전에서는 도구 이름을 지정하는 `live_codex_question_astra`로 RPC 경로를 실제로 확인한다.

## 다음 프롬프트 제안

- app-server의 정식 제안 API(`thread/prediction/request`)는 0.164.0에서 아직 구현되지 않았다. 그래서 1.11.2부터 Codex 데스크톱 앱처럼 실험 API `thread/sample`을 쓴다(`app_server::spawn_prompt_suggestion`). 이전의 별도 `codex exec --ephemeral`·luna 모델 방식과 대화 잘라내기·JSON 이벤트 판별 코드는 제거했다.
- 요청은 `threadId`, `expectedTurnId`(방금 끝난 턴), 고정 지시문 `PROMPT_SUGGESTION_INSTRUCTIONS`, `effort: "low"`, `turnTrigger: "prompt_suggestion"`이다. 그 스레드의 모델과 캐시된 문맥에서 응답 하나만 만들고 대화에 턴을 남기지 않는다. 별도 제안 모델은 없다.
- 영속 루트 스레드만 샘플링할 수 있다. 샘플이 도구를 호출하려 하면 `text`가 비어 오고 버린다. 결과는 `clean_prompt_suggestion`으로 한 줄로 정리한다.
- 요청 조건(`state.rs`의 턴 완료 처리): 턴이 성공했고, 제안이 켜져 있고, 그 턴을 실행한 모델(`active_cost_model`, 선택 중인 모델이 아님)이 Codex이며, 곁가지 대화가 아니고, 대기 프롬프트가 없을 때다. 백엔드는 화면 세션 ID를 Codex 스레드 ID(`backing_id`)로 바꿔 보낸다.
- 새 턴·세션 전환으로 `prompt_suggestion_seq`가 바뀌면 진행 중인 요청을 중단하고, 늦게 온 결과도 버린다. 제안마다 짧은 요청이 한 번 더 나가므로 `/prompt-suggestions off`로 끌 수 있다.
- 버전 동기화 때 `thread/sample`이 그대로인지, `thread/prediction/request`가 구현됐는지 확인하고, 정식 API가 동작하면 그쪽으로 바꾼다.

## 하위 에이전트에 넘어가는 지침

2026-12-22에 Codex 0.179.0에서 실측했다. 사용자가 그대로 두기로 해 코드는 바꾸지 않았다. Claude 쪽은 [턴 지침과 하위 에이전트 전달](Claude-Agent-SDK-호환성-업데이트.md)대로 막았다.

- `spawn_agent`는 `fork_turns`를 생략하면 메인 대화를 통째로 복사한다. 그래서 `developerInstructions`(기본 지침)와 `additionalContext`(역할, 응답 언어, 자동 지식)가 함께 넘어간다. `fork_turns="none"`이면 기본 지침만 메인 설정에서 물려받는다. DevezVibe가 생성할 때 이 지침을 따로 넣지는 않는다.
- 복사된 대화는 메인과 앞부분이 같아 첫 요청 대부분이 캐시에서 읽힌다(`gpt-6-luna` 16,968토큰 중 16,168). 복사 내용을 바꾸는 방법을 쓸 때는 이 재사용이 유지되는지 함께 잰다.
- 응답 중 추가 입력(`turn/steer`)의 `additionalContext`도 대화에 남아 그 뒤에 만든 하위 에이전트로 복사된다. 실행 중인 하위 에이전트에 사용자가 직접 입력하는 기능은 없다.
- 영향: `gpt-6.3-astra`의 하위 에이전트는 메인용 답변 규칙을 따라 했고(2회 모두), `gpt-6-luna`는 따르지 않았다(1회). 보고가 메인용 길이 제한이나 형식을 따를 수 있다.

| 시험한 방법 | 메인 | 하위 에이전트 |
|---|---|---|
| `features.multi_agent_v2.subagent_developer_instructions`에 "위 규칙은 메인용이니 따르지 말라"는 문구를 넣음 | 규칙 유지 | 따르지 않음, 지침 글은 복사본에 남음 |
| 위 키를 빈 값으로 두고 `features.multi_agent_v2.preserve_fork_prefix=false`를 더함 | 규칙 유지 | 기본 지침만 빠지고 역할과 언어는 남음 |
| 지침을 `collaborationMode.settings.developer_instructions`로 옮김 | 전달 안 됨 | 전달 안 됨 |

- 막아야 한다면 첫 방법이 가장 작다. 두 키는 공식 문서에 없지만 0.179.0 `app-server`가 `-c`로 받았다. `~/.codex/agents`의 전용 에이전트는 자기 파일의 지침이 우선해 이 문구를 받지 못한다.
- **미해결:** `collaborationMode.settings.developer_instructions`는 모델에 닿지 않는다. 그래서 매 턴 이 자리로 보내는 `CODEX_QUESTION_INSTRUCTIONS`(선택지 작성, 무응답 처리 안내)도 전달되지 않는다. 이 PC에 남은 0.173.0~0.179.0 대화 38개 모두 rollout의 `thread_settings_applied`에만 있고 개발자 메시지에는 없었다. 두 모델 모두 이 자리의 규칙은 따르지 않았고, 같은 문구를 `developerInstructions`나 `additionalContext`로 넣으면 따랐다. 질문 창 자체는 실행 설정(`default_mode_request_user_input`, `direct_only_tool_namespaces`)으로 열려 동작한다. 고치려면 기본 지침으로 옮긴다. 원인과 0.173.0 이전 동작은 확인하지 않았다.
- 기존 실제 질문 시험은 지침을 `developerInstructions`로 넣거나 요청문에 도구 이름을 적어 이 누락을 드러내지 못한다.
- 확인 방법: 모델에게 지침이 보이는지 묻는 답은 틀릴 수 있다. 실제로 보이는데 없다고 답했다. 하위 에이전트 rollout의 개발자 메시지로 판정하고, 메인이 규칙을 지키는지도 함께 본다. 메인 확인을 빼면 양쪽 모두 전달되지 않은 것을 해결로 착각한다. 시험 대화는 하위부터 `thread/delete`로 지운다.

## 확인 기록

### 2026-12-27 Codex 0.180.0 기준 갱신, MCP 진행 문구 수정, 1.11.123

- 0.179.0에서 0.180.0까지 스키마는 `account/organizationMessages/dismiss` 요청, `agentMessage.fileEnvironment`, `functionCallOutput`의 `kind`와 `isSteer`, `config/read`의 `excludeOrigins`, `experimentalFeature/list`의 `names`와 `compact`, 피드백과 게이트웨이 공지 타입 추가뿐이다. 제거된 메서드가 없고 오류 값과 요금제 목록도 같다. DevezVibe가 보내거나 해석하는 항목은 없다.
- **MCP 진행 문구:** #68972부터 결과를 나중에 주는 MCP 작업(2026-07-28 규격의 Tasks 확장)의 상태를 `item/mcpToolCall/progress`로 보낸다. 스키마에는 전부터 있었지만 실제로 오는 것은 이 버전이 처음이고, 조각이 아니라 매번 전체 문구다. 1.11.122까지는 문구를 이어 붙여 `}QueuedScanning 5 of 20 partitionsScanning 10…`처럼 보였다. 인자 아래의 상태 줄만 바꿔 쓰고, 완료 알림 없이 끝난 호출에서는 지우도록 고쳤다(`clear_mcp_status`). 인자를 남기는 이유는 같은 도구를 동시에 부를 때 문구가 같은 두 줄을 중복으로 거르기 때문이다. DevezVibe는 `mcp_2026_07_28`을 켜므로 이 확장을 지원하는 서버를 쓰면 바로 해당한다.
- **승인 검토 기본값:** #68884부터 검토자를 정하지 않은 `workspace-write` 대화는 자동 검토(`auto_review`)로 시작한다. 실제 `thread/start` 응답은 `:workspace`만 `auto_review`이고, 전체 접근(`never`)과 읽기 전용은 `user`다. DevezVibe에서는 조직 정책이 전체 접근을 막아 `:workspace`로 낮아진 대화만 해당하며, 승인 카드 대신 Codex가 판단한다. 아래 「권한의 단계적 전환」에서 낮춘 모드는 Codex의 승인 정책을 상속하기로 했으므로 코드는 바꾸지 않았다. `item/autoApprovalReview/*` 알림은 표시하지 않는다. `approvals_reviewer = "user"`를 설정한 PC는 이전과 같다.
- 기능 기본값은 `incremental_exec_tools`와 `statsig_gates`가 켜짐으로 바뀌었다. 뒤의 것은 원격 기능 스위치라, 같은 버전에서 동작이 다르면 `codex features list`로 비교한다. `-c` 허용 목록에서 빠진 키는 `incremental_tools_legacy_gcp`뿐이고, DevezVibe가 넘기는 6개 키로 초기화가 정상이었다.
- 실제 모델 목록은 9개, 기본 `gpt-6.3-astra`로 이전과 같다. 공식 요금표와 대조하다 할인이 끝난 `gpt-5.6-sol` 단가를 찾아 고쳤다([단가 문서](토큰사용량-단가-갱신.md)).
- `thread/prediction/request`는 여전히 `-32601 not implemented yet`이고 `thread/sample` 스키마도 같아 제안 방식은 그대로 둔다.
- 검증: Rust 전체 1,901개 통과와 42개 기본 제외, 실제 `live_codex_steer_cuts_the_answer_in_order`와 `live_codex_question_astra` 통과. 진행 문구는 로컬 모의 모델과 MCP 서버를 실제 0.180.0에 붙여, 1.11.122와 수정본의 실제 화면과 중단 뒤 화면을 비교했다. 외부의 실제 Tasks 지원 서버와 정책으로 낮아진 계정은 확인하지 않았다.

### 2026-12-22 Codex 0.179.0 재확인, 코드 변경 없음

- npm 최신 정식과 설치본 모두 0.179.0이라 2026-12-19 기준과 같다. 알파는 0.180.0-alpha.19까지 나왔지만 정식이 아니어서 반영하지 않았다. 스키마와 모델 목록은 다시 조회하지 않았다.

### 2026-12-19 Codex 0.179.0 재확인, 코드 변경 없음

- 최신 정식은 여전히 0.179.0이고 기준 스키마도 같다. 실제 모델 목록은 9개 그대로지만 `isDefault`가 `gpt-6.2-sol`에서 `gpt-6.3-astra`로 옮겨졌다(0.178.0의 자격 계정 기본값 변경이 이 계정에 적용됨). DevezVibe는 Codex 기본 모델을 고정하지 않아 그대로 따르고, 단가·색상·별칭은 이미 있다.
- Skydive는 Codex CLI가 아니라 ChatGPT 데스크톱 앱(macOS 26 이상, Windows 10 2004 이상, Windows는 단계적 노출)의 음성·화면 조작 기능이다(learn.chatgpt.com/codex/features/skydive, 2026-12-19 확인). 0.179.0 실행 파일, 음성 호스트, app-server 스키마 어디에도 `skydive` 문자열이 없어 DevezVibe에서 연동할 경로가 없다.

### 2026-12-18 Codex 0.179.0 기준 갱신, 코드 변경 없음, 1.11.85

- 0.178.0에서 0.179.0까지 스키마는 `thread/start` 요청과 응답의 선택 `isolatedDynamicTools`, `ConfigRequirements.workspaceAnnouncements`와 `WorkspaceAnnouncement` 타입 추가, 명령 승인 요청의 `approvalId` 설명 변경뿐이다. DevezVibe는 `isolatedDynamicTools`를 보내지 않고 config requirements도 읽지 않는다.
- 0.179.0(#67933)부터 샌드박스 명령을 샌드박스 밖에서 다시 실행할 때 같은 `itemId`에 새 `approvalId`로 승인을 다시 묻는다. 승인 카드는 JSON-RPC 요청 id로 관리하므로(`state.rs`의 `item/commandExecution/requestApproval`) 두 번째 요청도 새 카드로 뜬다. 코드로만 확인했고 실제 재시도 상황은 재현하지 않았다.
- 나머지 기능 항목(사이드바, Vim 모션, 사이드 챗의 persistent 추론 상속 해제 #67983 등)은 TUI 전용이라 해당 없다. MCP HTTP 시작 실패 뒤 다음 턴 복구(#67948)는 app-server 내부 수정이다.
- 실제 모델 목록은 9개, 기본 `gpt-6.2-sol`로 0.178.0과 같고 모두 단가 표에 있다.
- `thread/prediction/request`는 `experimentalApi`로 불러도 여전히 `-32601 not implemented yet`이라 제안은 `thread/sample`을 그대로 쓴다. `thread/sample` 스키마는 바뀌지 않았다.
- 설치된 Codex를 0.179.0으로 올렸고 `scripts/check-codex-compatibility.mjs --mode fixed --version 0.179.0 --update-baseline`으로 기준을 갱신했다.
- 검증: Rust 전체 1,792개 통과와 38개 기본 제외, 실제 `live_codex_steer_cuts_the_answer_in_order`와 `live_codex_question_astra` 통과.

### 2026-12-17 Codex 0.178.0 기준 갱신, 코드 변경 없음, 1.11.84

- 0.177.4에서 0.178.0까지 스키마는 `accountSession/add`와 `thread/images/read`, 기록 조회의 선택 `deferImages`와 `deferOutput`, `itemsRevision`, 턴 메타데이터 기록 종류, 오류 값 `gatewaySpendLimitExceeded` 추가와 `ThreadTurnsListTurn`의 `ThreadListTurn` 전환이다. `thread/turns/list`는 `deferImages`를 보내지 않으면 기존 항목을 그대로 돌려준다. 새 오류 값은 기존 지출 한도 오류처럼 원문 메시지로 표시한다.
- `app-server`가 `-c` 키를 검사하기 시작했다(위 판단 기준). DevezVibe가 항상 넘기는 키 6개는 하나씩, 그리고 한꺼번에 넣어 모두 초기화에 성공했다. 관리자 권한에서 복제하는 `mcp_servers.cua_repl` 전체 설정도 통과했다. `mcp_servers.devez-browser.*` 키는 허용 목록에 있지만 이 PC 설정에 그 서버가 없어 실제 연결은 확인하지 않았다.
- 실행 중인 스레드를 재개하면 끝나지 않은 항목의 `item/started`를 다시 보낸다(#67320). `start_item`이 항목 ID로 중복을 걸러 화면에 두 번 나오지 않는다(코드 확인, 실제 재연결은 미확인).
- 새 채팅 기본 모델을 GPT-6.3 Astra로 바꾼 것은 자격 있는 계정의 TUI 기준이다. 이 계정의 app-server 목록은 9개, 기본 `gpt-6.2-sol`로 0.177.4와 같고 모두 단가 표에 있다.
- `thread/prediction/request`는 여전히 `-32601 not implemented yet`이고, `thread/sample`은 같은 형식으로 제안을 돌려준다. 시험 스레드는 `thread/delete`로 지웠다.
- 검증: Rust 전체 1,792개 통과와 38개 기본 제외, 실제 `live_codex_steer_cuts_the_answer_in_order`와 `live_codex_question_astra` 통과. 설치된 Codex는 이미 0.178.0이었다. Sol, Terra, Luna의 전체 질문 시험은 실행하지 않았다.

### 2026-12-13 Codex 0.177.4 기준 갱신 — 질문 도구 노출 복구, 단가 추가

- 0.174.0→0.177.4 스키마는 `thread/environment/attach`, `thread/metadata/list`, `fs/createUniqueDirectory` 요청, `thread/sample/textDelta` 알림(`thread/sample`의 선택 `stream`), `Turn.clientTurnId`, 스레드 시작과 재개, 분기의 선택 `useSearchMcp`, 지출 한도 `unit`, 요금제 `hc_consumption`, `law`, `finserv` 추가와 `thread/turns/list` 응답 항목의 `ThreadTurnsListTurn` 전환이다. 새 항목은 기존 `Turn` 필드를 모두 갖고 `metadata`만 더해 재개 기록 읽기는 그대로다. 제안 요청은 `stream` 없이 보내 delta 알림이 오지 않는다. 새 요금제는 `plan_label`의 기본 변환(`Hc_consumption` 등)으로 보이며 공식 표시명은 확인하지 않았다.
- 0.175.0(#65357)부터 하위 명령의 `-c`는 legacy 키만 받는다. `app-server`는 검사를 건너뛰고, 제목 생성 `codex exec`의 `model_reasoning_effort`는 legacy 목록에 있다. 실제 0.177.4에서 DevezVibe와 같은 `-c` 인자로 app-server 초기화와 모델 목록이 경고 없이 정상이었고, exec는 허용 키를 통과시키고 미허용 키만 거절했다.
- 승인 검토 기본값은 0.175.0(#65236)에서 자격 있는 OpenAI 세션에 자동 검토로 바뀌었다가 0.176.0(#66480)에서 사용자 승인으로 돌아왔다. 0.174.0과 같아 낮춘 권한 모드의 승인 카드 흐름은 그대로다. 스키마의 `ApprovalsReviewer` 주석은 0.175.0 문구로 남아 있다.
- 실제 모델 목록은 9개(기본 `gpt-6.2-sol`)이고, 0.177.3 번들 카탈로그의 기본인 새 `gpt-6.3-astra`가 생겼다. 이 모델에는 추론 수준 `persistent`가 있으며, 표시명과 색상, Astra 계열 색상과 별칭은 이미 있다. 단가 표에 없어 2026-12-13 OpenAI 요금표 기준 $8/$40, 캐시 읽기 0.05배로 추가했다.
- `thread/prediction/request`는 0.177.4에서도 `-32601 not implemented yet`을 돌려준다. 같은 실제 턴 뒤 `thread/sample`은 DevezVibe와 같은 형식으로 제안 문장을 돌려줘 제안 방식은 그대로 둔다. 시험 스레드는 `thread/delete`로 지웠다.
- 0.176.0의 `codex exec --json` 이벤트 추가는 제목 생성이 `--json`을 쓰지 않아 해당 없다.
- `live_codex_question_astra`가 0.177.4에서 실패했다. Astra가 기본 질문 RPC 대신 `delivery: async` 질문을 보냈기 때문이다. DevezVibe 질문 지침으로 도구 이름을 지정한 같은 요청에서 0.174.0은 Astra, Sol, Luna 모두 RPC를 썼고, 0.177.4는 6.3 Astra까지 네 모델 모두 비동기 질문을 썼다. 원인은 0.176.0(#65952)의 `request_user_input` 지연 로딩이다. 위 판단 기준의 직접 노출 설정을 넘기자 네 모델 모두 RPC로 돌아왔다. 도구 이름 없이 자연어로만 질문을 요청하면 0.174.0에서도 Sol, Luna는 평문 질문, Astra는 비동기 질문이어서 그 부분은 이번 변화가 아니다.
- 검증: Rust 전체 1,780개 통과와 27개 기본 제외, 실제 `live_codex_steer_cuts_the_answer_in_order`와 수정 뒤 `live_codex_question_astra`(90초 무응답 대기, 직접 입력, 답변 후 실행, 취소, 새 작업 재개) 통과. 설치된 Codex도 0.177.4로 올렸다. 사용자 설정에 `direct_only_tool_namespaces`가 있는 환경과 Sol, Luna의 전체 질문 시험은 실행하지 않았다.

### 2026-12-05 Codex 0.174.0 기준 갱신 — 코드 변경 없음, 1.11.53

- 0.172.0→0.174.0 스키마는 `account/voiceSettings/read·write` 메서드, 훅 `onFailure`, 동적 도구 결과 형식, Guardian 검토 매개변수 변경, 이미지 생성 `imageMetadata`, `thread/delete`의 선택 `savedSideChatIds`, MCP 시작 상태 `durationMs`, `moderation.promptWellbeingResults` 추가와 `WebSearchProvider`·실시간 `voice` 제거다. DevezVibe가 호출·해석하는 메서드는 선택 필드 추가뿐이라 영향 없음.
- 기본값 변경: 추론 요약 동시 출력(#62903), 항목별 사용량 귀속 제외(#63219), MCP 연결 공유(#62552). 실제 0.174.0 app-server로 스레드·턴을 돌려 `thread/tokenUsage/updated`와 `turn/completed`가 정상임을 확인했다.
- 실제 모델 목록은 8개(기본 `gpt-6.2-sol`)로 0.172.0보다 줄었고 모두 단가 표에 있다.
- `account/read`는 ChatGPT 워크스페이스 라우팅 조회를 기다리며, 이것이 시간 초과되면 `-32603`으로 실패한다(2026-12-05 실사용 재현, 직후 재시도는 1초 안에 정상). 시작 시 1회 재시도 후에도 실패하면 세션을 열고 원인·조치를 안내하도록 바꿨다(`src/main.rs`의 `codex_account_error_notice`).

### 2026-11-30 Codex 0.172.0 기준 갱신 — 코드 변경 없음

- 0.171.0→0.172.0 스키마는 오류 값 `apiKeySpendLimitExceeded`·`projectSpendLimitExceeded`·`organizationSpendLimitExceeded`, 모델 정보 `daybreakAvailability`, 스레드 `daybreakProgramPropagationEnrolled`, Bedrock `providerId`, 앱 도구 `approvals_reviewer`, `thread/sample`의 선택 `model` 추가다. 지출 한도 오류는 안전 차단이 아니어서 기존처럼 메시지 원문으로 표시하고, 제안은 스레드 모델 상속을 유지한다.
- 기본값 변경: 캐시된 도구 목록이 있는 stdio MCP 서버는 첫 도구 호출 때 시작한다(#62366). MCP 목록에 시작 전 상태가 더 자주 보일 수 있으나 기존 상태 표시로 처리된다. 실제 화면은 확인하지 않았다.
- 실제 0.172.0 app-server 모델 목록 10개(기본 `gpt-6.2-sol`)는 0.171.0과 같고 모두 단가 표에 있다.

### 2026-12-31 안전 차단(`misalignmentPolicyViolation`) 확인 카드

- `Potentially unintended activity` 차단은 요청이 아니라 대화를 멈춘다. 막힌 턴을 `thread/revert`로 빼도 같은 모델의 다음 메시지와 압축이 다시 막혔다(0.180.0 세션 한 건). 그래서 이 차단은 되돌리지 않고 순정 TUI의 `chatwidget/misalignment_policy.rs`, `app/misalignment_policy.rs`와 같은 규칙으로 붙든다. `cyberPolicy`, `bioPolicy`는 기존처럼 되돌린다.
- 감지 내용은 실시간 `error`, `turn/completed`의 `error.misalignment`(`detailedExplanation`, `steer.message`)로만 온다. 기록에는 저장되지 않아 다시 연 대화는 새 대화와 다른 대화만 고를 수 있다. 설명은 64KiB, 지시는 1,024바이트까지만 받는다.
- 이어서 진행은 `steer.message`를 그대로 `turn/start`로 보내고 `responsesapiClientMetadata.misalignment_override`에 `{"timestamp": 밀리초}`를 글자로 넣는다. `additionalContext`는 빼야 기존 지침이 유지되고 확인한 지시에 다른 글이 붙지 않는다.
- 순정과 다른 점: 순정은 대기 메시지와 초안을 지우지만 여기서는 보내지 않고 입력창에 남긴다. 에이전트 센터 항목은 없는 기능이라 뺐고, 사이드 대화에서는 닫기만 제공한다.
- 카드는 `keep_stopped_card`가 다시 띄운다. 새 전송 경로를 만들면 `chat_stopped`로 막는지 확인한다.
- 실제 차단 없이 시험하는 방법: 임시 `CODEX_HOME`의 `config.toml`에 `model_provider`로 로컬 가짜 Responses 서버를 지정하고(`requires_openai_auth = false`, `supports_websockets = false`), `response.failed`에 `code: misalignment_policy_violation`을 돌려준다. 화면은 [ConPTY 절차](Windows-호스트-통합-주의.md)로 본다. 새 `APPDATA`에는 `settings.toml`에 `codex_provider_enabled = "true"`, `claude_provider_enabled = "false"`를 넣어야 입력이 실제 Claude로 가지 않는다.
- 카드가 열려 있을 때 `PageUp`/`PageDown`이 스크롤로 가지 않던 결함을 `observe_composer_key_with_scroll`에서 고쳤다. 1.11.157의 승인 창 스크롤은 렌더러 시험만 통과했고 키 경로를 시험하지 않아 휠만 됐다.

### 2026-11-23 Codex 0.171.0 기준 갱신 — 코드 변경 없음

- 0.170.0→0.171.0 스키마는 `modelProvider/default/set`·`thread/realtime/list`·`thread/search/cancel`·`thread/search/stream`(취소 포함) 요청, `thread/search/partial` 알림, 오류 값 `bioPolicy`, 선택 필드(`environmentId`, `AccountUpdatedNotification.reason` 등) 추가와 서버 요청 `currentTime/read` 제거다. DevezVibe는 제거·추가 항목을 쓰지 않고 `thread/sample`도 그대로다.
- 릴리스 신기능(TUI 작업 공간 기본 켬, `codex exec --remote`, `/rc`)은 app-server 계약 밖이다. 새 GPT-6.2 Sol(기본)·Astra는 0.169.1 기록대로 이미 단가 표에 있다.
- 실제 0.171.0 app-server 모델 목록 10개는 0.170.0과 같고 모두 단가 표에 있다.

### 2026-11-21 `agentMessage.moderation.display` 반영

- `src/state.rs`의 `moderated_answer_text`가 `version` 1의 `hide`·`block`이면 답변 본문을 숨김·차단 안내로 바꾼다. `show`, `null`, 모르는 모드나 버전은 서버 `text`를 그대로 쓴다. 완료 항목과 기록 복원이 모두 `active_item_block`을 거치므로 두 경로에 적용되고, 복사용 마지막 답변도 안내 문구가 된다.
- 실시간 delta는 완료 전까지 받은 글자를 그대로 보이고, 완료 항목이 오면 안내로 바뀐다. `hide`·`block`일 때 서버가 `text`에 원문을 넣는지는 실제 응답으로 확인하지 않았다. `show`의 `annotation`(상담 안내)은 표시하지 않는다.

### 2026-11-20 Codex 0.170.0 기준 갱신 — 코드 변경 없음, 1.11.22 배포

- 0.169.1→0.170.0 스키마 차이: `AgentMessageDisplay`가 `mode`(`show`·`hide`·`block`)·`version` 유니온으로 바뀌고(웰빙 안내 대체, 보안 차단), `UserVerificationVerifyResponse.biometricType`과 Guardian 설명이 추가됐다. DevezVibe는 둘 다 해석하지 않는다. 기록 복원 때 숨김·차단 표시 반영은 사용자 요청이 없어 넣지 않았다.
- 릴리스 신기능(TUI 실시간 음성, OTLP 헤더 갱신, 환경별 동명 MCP 서버)은 app-server 계약 밖이다. `thread/prediction/request`는 스키마에 계속 있으나 실제 호출은 하지 않았고 제안은 `thread/sample`을 유지한다.
- 실제 app-server 모델 목록 10개는 0.169.1과 같고 모두 단가 표에 있다.

### 2026-11-18 Codex 0.169.1 기준 갱신 — 단가만 추가

- 0.169.1 릴리스 노트는 변경 요약이 없고, `generate-ts --experimental` 스키마는 0.169.0과 SHA-256까지 같다. 기준 버전만 0.169.1로 갱신했다. `thread/prediction/request`는 여전히 없으므로 제안은 `thread/sample`을 유지한다.
- 실제 app-server 모델 목록이 10개로 늘었고 새 `gpt-6.2-sol`·`gpt-6.2-astra`가 단가 표에 없어 추가했다.

### 2026-11-16 Codex 0.169.0 기준 갱신 — 코드 변경 없음

- 0.167.0→0.169.0 스키마는 `account/securitySetup/read`·`modelProvider/list`·`modelProvider/config/write`·`thread/prepareApprovedPlan` 요청과 선택 필드(`moderation`, `contentTokenCount`, `environments`, `outputDeferred`, `currentAccountOnly` 등), 오류 값 `inferenceHookDenied` 추가뿐이다. 서버 요청·알림 메서드는 변하지 않았고 `suggest` API도 없다.
- `thread/list`의 `currentAccountOnly` 기본값은 false라 재개 목록은 그대로다. `codex exec`의 미신뢰 폴더 설정 차단은 제목·제안 실행이 임시 폴더와 `--ignore-user-config`를 써서 영향이 없다.
- 실제 0.169.0 app-server 모델 목록 8개는 모두 단가 표에 있다.

### 2026-09-10 필수 호환성 수정 및 검수 — 미배포

- 병렬 구현 범위는 승인된 네 항목뿐이다. Codex 요청 분기와 MCP 표시, Claude SDK 상향·사용량 최적화를 분리 구현하고 독립 읽기 전용 검수와 별도 MCP 실행 검증을 수행했다. 의도적인 질문 중단 방식·권한 정책은 유지했다.
- `openai/userVerification`은 일반 허용 창으로 표시하지 않고 지원하지 않는 환경임을 안내한 뒤 `decline`한다. 알 수 없는 문자열·숫자·명시적 null 모드도 거절한다. 이미 다른 입력을 기다리는 경우에는 기존 입력을 보존하고 새 요청만 `cancel`한다. 기존 `form`, `openai/form`, `openaiForm`, 생략 모드와 URL 흐름은 유지한다. 인증 challenge는 안내에 출력하지 않는다.
- 실제 Windows Codex 0.154.0의 `userVerification/status`는 `-32603`, `unavailable/providerUnavailable`, `User verification is not available in this build.`를 반환했다. 공식 `codex-rs/user-verification/src/lib.rs`의 네이티브 제공자도 macOS에 한정된다. 생체 인증 등록·검증·설정 변경은 수행하지 않았고 성공 경로는 지원한다고 주장하지 않는다.
- MCP 목록과 상세 화면에 `runtimeStatus`, `toolsError`를 반영했다. 시작 전·연결 중·연결됨·로그인 필요·실패·취소·비활성을 구분하고, null/미지 런타임 상태는 미확인으로 표시한다. 필드가 없는 구버전과 Claude의 `status/error` 해석은 유지한다. 도구 조회 실패는 정상적인 도구 0개와 구분해 오류 사유를 제공한다.
- 시작 실패 복구는 기존 `startupStatus/updated`의 목록 갱신 경로를 유지한다. 재조회된 정상 목록으로 과거 실패를 지우는 시험을 추가했다. 독립 검수에서 시험 데이터의 잘못된 목록 상태 `ready`를 찾아 `connected`로 정정하고 실제 연결 표시까지 검사하도록 보강했다. 시작 알림의 `ready`와 목록의 `connected`를 혼동하지 않는다.
- 실제 MCP 검증은 임시 `CODEX_HOME`과 제어 가능한 MCP 서버를 사용했다. 같은 Codex 프로세스·같은 임시 대화·같은 구성에서 도구 조회 실패(`runtimeStatus: failed`, 구체 `toolsError`) → `config/mcpServer/reload` → 정상 빈 목록(`connected`, `toolsError: null`, `tools: {}`)을 확인했다. 정상 도구 1개와 threadId 없는 조회의 `runtimeStatus: null`도 확인했다. 사용자 설정·인증을 변경하지 않았으며 시험 프로세스 트리 종료 후 잔여 프로세스가 없음을 확인했다.
- 실제 응답 근거는 `%TEMP%/devez-mcp-qa-e5cfac27046741d7b39871fe6a6cb9ed/results.json`과 `recovery-results.json`에 있다. 화면 표시 자체는 Rust 상태·목록·상세 시험으로 확인했으며 실제 터미널을 직접 조작한 검증은 아니다.
- 최종 검증 결과:
  - 일반 시험 1,276개 통과, 실패 0, 기본 제외 13개. 이번 수정의 새 Rust 회귀시험은 6개이며, 작업 중 별도로 유입된 UI 변경의 시험 2개도 최종 통합 실행에 포함됐다.
  - `cargo test live_codex_ -- --ignored --nocapture --test-threads=2`: 실제 검사 10개 모두 통과(528.72초). 네 모델·23개 추론 수준의 작업 목록/질문/마우스 응답, 자연어 직접 입력, 비동기 질문 복구, 네 모델의 90초 무응답·답변 후 실행·취소·새 작업 재개, 연결 종료, 과거 계획 모드 대화 재개, 권한 적용을 포함한다.
  - 실제 Claude 자동 모드 검사 1개와 최신 SDK 번들의 시작·대화·재개·즉시 중단·후속 대화 통과. 세부 내용은 Claude 호환성 문서를 따른다.
  - Release 빌드·실행 버전 1.8.17 확인, 기존 사용하지 않는 코드 경고 3건은 유지. 독립 검수에서 남은 제품 결함 없음. 별도 터미널 화면 검사 2개는 실행하지 않았다.
  - Codex 기준을 0.154.0으로 갱신한 뒤 `--mode fixed --version 0.154.0` 재검사에서 스키마 일치 확인. SHA-256은 `0273c95bda7341893a89cb61cbde3127ec4f269100db376978724040777b5d10`이다. 비교용 schema-current.ts는 기준 갱신 과정에서 제거됐고 같은 최신 내용은 schema.ts에 있다.
- 작업 중 별도로 추가된 `src/renderer.rs`의 하위 에이전트 행 표시와 `src/main.rs`의 문단 간격 지침 변경은 되돌리지 않았으며 이번 네 항목의 독립 검수 범위와 구분한다. 최종 일반 시험은 이를 포함한 소스로 수행했고, 마지막 소스 변경을 포함한 Release 재빌드도 통과했다. 실제 Codex 질문 전체 검사는 별도 지침 변경 전 소스로 통과했다.
- 배포 대기 노트를 작성했다. 제품 버전 상향·커밋·푸시·공개 배포는 하지 않았으며 아래 내용은 초기 점검과 계획 당시 기록이다.

### 2026-09-10 Codex 0.154.0 최신 기능 점검 — 구현 전

#### 승인된 후속 구현 계획

- 사용자 요청: 의도적으로 다른 동작과 선택 기능을 제외한 네 항목을 모두 구현하고 병렬 작업·검수까지 수행한다. 구현 대상은 사용자 인증 요청 분기, MCP 상태/도구 조회 실패 표시, Claude SDK 0.3.267 상향, Claude 사용량 조회의 불필요한 대화 파일 스캔 생략이다.
- 병렬 분담: 인증 담당은 요청 수신·응답과 입력 시험, MCP 담당은 `src/integrations.rs` 파싱·상태 표시·복구 시험, Claude 담당은 npm 의존성·브리지·관련 시험을 맡는다. 루트는 통합 검증·문서·스키마 기준을 관리한다.
- 인증 구현 판단: 실제 플랫폼 지원과 계약을 확인한다. 지원하지 않는 인증을 일반 허용으로 처리하지 않으며, 이 환경에서 인증을 지원하지 않으면 이유를 알리고 요청을 명시적으로 거절한다. 실제 사용자의 생체 인증 등록이나 기존 설정을 변경하는 검증은 하지 않는다.
- 검증 기준: 각 수정의 실패 입력과 정상 복구 시험, 기존 폼·질문·Claude 상태 호환, 최신 SDK 브리지 검사, Rust 전체 시험, 최신 Codex 실제 모델 질문·재개 검사, Release 빌드, 독립 검수와 발견 문제 재검증을 수행한다. 인증 장치·계정 자격 때문에 검증할 수 없는 경로는 별도 기록한다.
- 제외 범위: 비동기 질문의 중단 방식, 권한 정책, worktree/공유 서버 등 별도 기능은 유지한다. 이번 요청에는 공개 배포가 포함되지 않으므로 버전·공개 패키지는 변경하지 않는다.

- 기준 소스는 `c74b0f1`(Devez Vibe 1.8.17), npm 최신과 설치 CLI는 모두 `0.154.0`이다. 공식 릴리스 날짜는 2026-09-09다.
- 공식 근거: [Codex 변경 이력](https://learn.chatgpt.com/docs/changelog), [0.154.0 릴리스](https://github.com/openai/codex/releases/tag/rust-v0.154.0), 해당 CLI가 생성한 실험 기능 포함 TypeScript 스키마.
- `node scripts/check-codex-compatibility.mjs --mode latest`는 기존 `0.153.2` 기준과 달라 종료 코드 1을 반환했다. 생성 타입 파일 20개 추가, 삭제 없음. 전체 스키마 차이는 기존 기능의 실패를 뜻하지 않는다. 기준은 갱신하지 않았고 `artifacts/codex-compatibility/schema-current.ts`와 비교 보고서를 남겼다.
- 현재 스키마 SHA-256: `0273c95bda7341893a89cb61cbde3127ec4f269100db376978724040777b5d10`.

| 항목 | 판단 | 현재 구현과 필요한 조치 |
| --- | --- | --- |
| MCP 사용자 인증 요청 | 우선 적용 필요 | 신규 `mode: openai/userVerification`에는 `title`·`description`·`challenge`가 오고 `requestedSchema`가 없다. `begin_server_request`는 URL 외 모드를 폼 경로로 보내며, 스키마 없음은 `mcp_schema_is_message_only`에서 참이어서 `McpApproval`의 일반 허용 창으로 들어간다. 인증 요청 문구와 증명 생성이 누락된다. 미지원 모드를 명시적으로 거절/안내하거나 `userVerification/status/enroll/verify`와 연결해야 한다. 정적 경로 확인이며 실제 인증 챌린지 재현·서버의 잘못된 허용 응답 수용 여부는 미확인이다. 인증 우회가 확인된 것은 아니다. |
| MCP 도구 조회 실패·연결 상태 | 적용 필요 | `McpServerInfo::from_value`는 `status`와 `error`만 읽고 Codex의 `runtimeStatus`, 새 `toolsError`를 읽지 않는다. `panel_item`은 상태가 없으면 도구 0개여도 연결됨으로 표시할 수 있다. 시작 알림과 별개인 도구 탐색 실패를 정상 빈 목록과 구분해 표시해야 한다. |
| 작업을 계속하며 답하는 비동기 질문 | 별도 기능 적용 후보 | 공식 0.154.0은 실행을 계속하면서 선택지·직접 입력을 받는다. 현재 비동기 질문은 턴을 중단하고 답을 새 턴으로 보내도록 의도적으로 구현돼 있다. 수신·초안 보존·답변·재개는 이미 지원하지만 동시 진행 동작은 다르다. 기존 대기 요구와의 관계를 결정한 뒤 답변 전달·중복·취소를 함께 설계해야 한다. 질문 없는 비동기 텍스트는 일반 응답 표시 경로로 처리한다. |
| Astra 모델 | 이미 지원 | 기존 모델 목록·별칭·표시 경로가 있고, 실제 0.154.0의 `model/list`에서 `gpt-6-astra`와 Sol·Terra·Luna를 확인했다. 모델 추가만을 위한 배포는 불필요하다. |
| Luna Reserve와 사용량 조회 | 선택 기능 | `supportsLunaReserve`, `ordinaryUsageAllowed`, `normalModelSlug`가 추가됐다. 현재 자동 대체 모델 전환은 없으며 지원 플래그를 선언하지 않는다. 기능 도입 시 서버의 사용 허용 응답과 계정 자격을 사용해야 하고 잔여 비율로 복구를 추정하면 안 된다. `excludeResetCreditDetails`는 상세 크레딧을 쓰는 화면과 분리한 백그라운드 조회에 한해 검토한다. |
| 플러그인 갱신·MCP 인증 갱신·승인 문맥 보존 | CLI 내부 수정 | 최신 CLI를 실행하면 들어오는 수정이다. Devez의 실제 연결 환경에서 개별 문제 재현과 해결 검증까지 한 것은 아니다. |
| worktree 생성·Windows 공유 서버·다른 앱 점유 대화의 읽기 전용 재개 | 선택 기능 | 현재 전용 worktree 조작·공유 daemon 연결 경로는 없고 `AppServer::spawn`이 자식 서버를 실행한다. 새 실행/세션 관리 UI 작업으로 분리한다. 다른 앱 점유 대화의 재개 오류·읽기 전용 전환은 실제 다중 앱 환경에서 추가 검증이 필요하다. |
| 원격 환경·스레드 originator·Daybreak·생체 인증 타입 | 필요 경로만 적용 | 대부분 선택 필드·추가 메서드라 기존 로컬 세션 요청에 필수 인자가 추가된 것은 아니다. 경로 타입 변경은 문자열 표현을 유지한다. |
| `codex mcp-server` 제거 | 직접 영향 없음 | Devez는 `codex app-server`를 실행한다. |

- 실행 확인: 별도 0.154.0 app-server에서 `initialize`, 숨김 포함 전체 `model/list`(8개, 다음 페이지 없음), `account/rateLimits/read`에 `excludeResetCreditDetails: true`를 넣은 조회가 정상 응답했다. 계정 데이터는 보고서에 저장하지 않았다.
- 시험: Rust 일반 시험 1,268개 통과·실패 0·제외 13개, Claude 브리지 자체 검사 통과. 이번에는 실제 모델 턴과 네 모델 질문 전체 조합·재개·중단·연결 종료 검사를 실행하지 않았다. API 조회 성공과 제품 전체 실행 검증을 구분한다.
- 이번 변경은 점검 기록과 비교 산출물뿐이다. 제품 코드·SDK 의존성·스키마 기준·배포 버전은 변경하지 않았다.
- 후속 순서: 사용자 인증 모드 분기와 MCP 오류 표시 → 관련 입력/상태 검사 → 최신 모델 질문·재개 검사 → 검토한 스키마 기준 갱신. 기존 권한 정책은 이번 기능 점검으로 변경하지 않는다.

### 권한의 단계적 전환

- 사용자 지시에 따라 Codex는 새 대화·재개·분기·새 턴에서 전체 접근(`:danger-full-access`)과 승인 요청 없음(`never`)을 먼저 적용한다. 권한 프로필·격리 모드·승인 정책이 정책상 거절된 경우에만 작업 폴더 수정(`:workspace`), 읽기 전용(`:read-only`) 순으로 재시도한다. 2026-12-30부터는 컴퓨터 사용 승인을 받기 위해 `never` 대신 `mcp_elicitations`만 켠 `granular`를 보낸다([이유](Windows-호스트-통합-주의.md)의 「Codex 연결」).
- 낮춘 모드에서는 실행 중인 Codex의 승인 정책을 상속한다. 인증 실패·연결 오류·명령 실행 실패·일반 거절은 재시도하지 않으므로 이미 실행한 명령을 반복하는 복구가 아니다. 모두 거절되면 오류를 그대로 알린다.
- 역할이 명시한 읽기 전용 제한은 그대로 적용한다. 상태 표시는 요청한 최고 모드가 아니라 실제 성공한 모드를 보여 준다. 새 턴에서는 최고 허용 모드를 다시 우선 시도한다.
- 2026-09-10 사용자 요청으로 `/permissions`를 모든 제공자의 자동완성·도움말·명령 처리에서 제거했다. `/permission`과 `/permissions` 직접 입력은 인자 유무와 관계없이 미등록 명령 안내로 끝나며 권한 화면이나 모델 요청을 실행하지 않는다. 권한 정책과 승인 처리 자체는 유지한다. 관련 검사 17개가 통과했으며 실제 제공자 연결 검사 2개는 기본 제외로 실행하지 않았다.
- 설치된 0.153.4의 `permissionProfile/list`에서 세 내장 프로필을 확인했다. 조직 제한이 없는 현재 계정에서는 직접 낮은 프로필 적용과 최고 모드 적용을 실제 API로 확인하며, 정책 거절과 단계적 재시도는 모의 응답으로 검사한다.
- 거절 판정은 권한 설정 관련 오류에 한정한다. Codex 갱신 시 오류 문구가 달라지면 `permission_configuration_rejected`와 재시도 검사를 함께 대조한다.
- 일반 검사 1,224개와 Claude 브리지 자체 검사가 통과했다. 실제 Codex의 새 대화·첫 턴·저장된 대화 재개에서 전체 접근과 승인 요청 없음이 적용되는 것을 확인했다. 모든 단계 거절 시 오류 유지, 승인 정책 거절 시 하향 전환, 인증·명령 오류 미재시도도 모의 응답으로 검사한다.
- 권한 변경 후 네 모델의 자연어 질문·직접 입력·최종 응답 전달도 재검증했고, Release 빌드가 통과했다. 권한 변경은 아직 배포하지 않았다.

### 2026-09-09 질문 기능 전체 흐름 재점검

- 범위는 Codex 질문의 수신·선택지·직접 입력·키보드·마우스·전송·중복 알림·취소·연결 종료·재개다. 공통 질문 화면과 상태 로직은 일반 시험으로 함께 검사하며, Claude 실제 모델은 이번 실제 실행 범위에 포함하지 않는다.
- 1.8.6의 일반 시험이 모두 통과해도 아래 결함은 남아 있었다. 기존 검증은 도구 이름을 지정한 단순 질문과 정상 답변에 치우쳤고, 실제 전송 입력·전송 실패 후 상태·중복 이벤트·중단 완료와 확인 입력의 순서를 검사하지 않았다.

| 재현한 문제 | 사용자 영향 | 수정과 재현 검사 |
| --- | --- | --- |
| 같은 질문 요청이 재수신되면 취소 처리 | 작성 중인 답변이나 질문 창이 사라짐 | 같은 요청은 재처리하지 않고, 서로 다른 비동기 질문도 기존 답변을 덮어쓰지 않음 |
| 비동기 답변을 일반 초안 전송과 같은 경로로 변환 | 보내지 않은 초안 이미지가 전송되고 질문 문구의 앱 참조가 활성화됨 | 답변은 순수 텍스트로 보내고 초안·첨부·선택한 참조를 보존 |
| 답변 전송 실패를 오류 알림만으로 처리 | 미전송 답변 복구 불가, 대기 중인 다른 작업이 시작될 수 있음 | 동기·비동기 미전송 답변을 초안에 보관하고 후속 작업 대기 유지 |
| 턴 중단 확인 전에 답변을 누르면 제출을 버림 | 사용자가 확인을 다시 눌러야 함 | 확정한 답변을 보관했다가 중단 완료 후 한 번만 전송하고, 그 전에 취소 가능 |

- 결정적인 재현 검사는 `src/question_audit_tests.rs`에 둔다. 실제 전송 배열에서 이미지·앱 참조가 제외되는지, 초안 보존, 여러 질문의 답변 완결성, 보조 키 오제출, 오래된 턴 알림, 중복 질문, 빠른 확인 뒤 취소·연결 종료를 포함한다.
- 실제 모델 시험도 `AppState::turn_input`, `prepare_codex_turn_context`, `apply_codex_tool_policy`, `apply_codex_question_mode`를 사용한다. 중간 점검에서 공통 지침을 Codex에 곧바로 전달한 시험은 제품에서 제거하는 Claude 전용 지침까지 포함했으므로 최종 검증 근거로 사용하지 않는다.
- 자연어 질문 시험은 도구 이름을 지정하지 않고 제품 지침으로 질문을 유도한다. 직접 입력 칸에 실제로 도달했는지, 전송 결과에 입력값이 있는지, 모델의 최종 응답에 그 값이 있는지 각각 검사한다. 한 모델의 실패로 다른 모델의 정리 작업을 취소하지 않는다.
- Luna가 정상 전달된 선택지 밖의 시험 문자열 대신 기본 선택지를 반환한 경우도 관찰했다. 직접 입력을 권장값으로 치환하지 않도록 질문 지침을 보강했다. 자연어 시험에는 선택지 밖의 문자열도 그대로 반환하라는 사용자 요구를 명시하며, 임의 과제에서 모델의 의미 해석까지 항상 같다고 보장하는 검사는 아니다.
- 일반 시험 1,222개를 통과했다. 이 중 새 재현 검사 11개는 수정 전 실패한 경로와 입력·상태 경계를 다룬다. 실제 모델 실행형 시험은 별도 9개이며 일반 시험에서 자동 실행되지 않는다.
- 실제 모델 검증은 설치된 Codex와 앱의 상태·전송 함수로 수행한다. 사용자가 실행 중인 설치본의 터미널 화면·한글 입력기를 직접 조작한 검증과는 구분한다.
- Windows에서 모델이 저장한 UTF-8 파일의 선두 인코딩 표식을 답변 문자로 비교하던 시험 오류도 수정했다. 표식만 제외하고 나머지 답변은 정확히 비교한다. 제품의 답변 변환으로 처리하지 않는다.
- 질문 기능만 수정한 시점의 Release 빌드와 실행 확인도 통과했다. 당시 버전 표시는 1.8.6이며, 실행 파일의 SHA-256은 `84366055349838E4A0481176264625AB31FBEFD64C060568E325BC9D32A8CF78`이다. 이후 권한 변경을 포함한 빌드 및 기존 공개 1.8.6 설치본과 구분한다.
- 최종 실제 실행 결과는 Codex 0.153.4에서 아래와 같다. 실행형 시험 9개 중 일괄 실행에서는 8개가 통과했고, 파일 인코딩 표식 비교를 수정한 뒤 나머지 Astra 장시간 시험도 재실행하여 통과했다. 확인된 제품 결함을 남긴 채 시험을 제외한 항목은 없다.

| 실제 검사 | 결과 |
| --- | --- |
| 네 모델의 지원 추론 수준 전체 | 23개 조합에서 작업 목록·질문·마우스 선택·답변 전달 통과 |
| 제품 지침과 자연어 질문 | 네 모델 모두 직접 입력값의 전송과 최종 응답 확인 |
| 장시간 대기와 취소 | 네 모델 모두 90초 무응답 중 파일 미생성, 답변 후 파일 내용 일치, 별도 질문 30초 후 취소 및 새 작업 재개 통과 |
| 연결 종료 | 네 모델 모두 답변 대기 중 종료 후 파일 미생성 |
| 이전 계획 모드 대화 재접속 | 작업 목록 갱신·질문·선택 응답 통과 |
| 비동기 질문 복구 | Astra 질문 수신·턴 중단·10초 대기·답변 후 실제 최종 응답 통과 |

- 이번 추가 수정은 1.8.7에 포함해 배포했다. 최종 일반 시험 1,226개와 공개·설치 실행 파일 검증을 통과했으며, 아래 1.8.6 기록의 통과 수와 배포 검증은 이전 배포 시점의 기록이다.

### 선택 질문의 응답 대기

- Codex 0.153.4의 기본 질문은 `features.default_mode_request_user_input=true`로 활성화한다. 매 `turn/start`에 `collaborationMode.mode: default`를 지정하고 질문 전용 지침을 함께 전달한다(2026-12-22 확인: 이 지침은 모델에 닿지 않는다, 위 "하위 에이전트에 넘어가는 지침" 참고). 기존 1.8.4 대화에 남은 계획 모드도 여기서 되돌린다. 선택 모델·추론 수준·역할별 쓰기 권한은 유지하고 `turn/steer`는 현재 설정을 바꾸지 않는다.
- **1.8.4 판단 정정:** `isBlocking: false`를 모델이 답변 전에 실행을 계속한다는 뜻으로 해석했으나, 이는 화면 표시 방식의 힌트다. 기본 질문 RPC는 일반 모드에서도 사용자의 응답을 보낼 때까지 도구 결과를 반환하지 않는다. 계획 모드를 강제하면 `update_plan`이 금지되는 별도의 문제가 있으므로 그 방식을 사용하지 않는다.
- Astra의 `request_user_input_async`는 별개다. `agentMessage`의 `delivery: async`와 `questions`로 전달되며 이를 기본 질문 RPC와 혼동하지 않는다. 비동기 질문은 현재 턴을 중단하고 기존 질문 창에 보존한다. 턴 종료 확인 후 사용자가 제출한 답변을 같은 대화의 새 사용자 입력으로 전달한다. 응답할 RPC가 없으므로 가짜 RPC 답변이나 빈 답변을 보내지 않는다. 기본 질문 RPC가 답변 없이 해제되는 경우에는 기존 중단 처리를 유지한다.
- 1.8.5의 비동기 질문 일괄 실패 처리는 질문을 표시하지 못하는 회귀였다. 기본 질문만 명시적으로 호출하도록 유도한 검증으로는 비동기 경로를 검증할 수 없다. `cargo test live_codex_async_question_recovery -- --ignored --nocapture`로 실제 Astra 비동기 질문·턴 중단·10초 대기·답변 후 재개를 별도 검증한다. 실제 응답의 `options: null`도 정상적인 직접 입력 질문으로 취급한다.
- 비동기 질문은 수신 후 턴 중단으로 대기하므로 이미 시작된 도구 실행까지 되돌린다는 보장은 없다. 기본 질문 RPC 우선 지침은 유지한다.
- 수정 후 일반 시험 1,211개와 실제 Codex 0.153.4·Astra의 비동기 질문 복구 시험을 통과했다. 별도 실행형 시험 8개는 일반 시험에서 제외되며, 이 중 새 비동기 복구 시험만 이번에 실행했다. 1.8.6으로 배포했으며 공개 실행 파일과 빌드 산출물의 SHA-256 일치 및 설치 후 실행 버전을 확인했다.
- 질문은 시간 경과로 자동 응답하지 않는다. Codex 취소는 빈 답변을 보내지 않고 턴을 중단한다. 일부 질문의 답만 제출하지 않으며, 밀린 화면 상태를 먼저 반영하여 취소 대상 턴을 맞춘다. 질문 대기 중 오래된 상태 조회 결과로 대기를 끝내지 않는다.
- 밀린 화면 상태 반영(`flush_before_question`)은 보류 알림이 하나도 남지 않을 때까지 반복한다. 질문 앞 턴이 답변을 두 번 이상 낸 경우 한 번만 풀면 풀린 답변 조각이 새 대기 글을 만들어 다음 턴 시작 알림을 다시 보류했다. 그러면 질문 취소가 끝난 턴을 중단하려다 `expected active turn id … but found …`(-32600)로 실패한다.
- 확인 키를 누르고 있을 때 다음 질문까지 자동 선택되지 않게 한다. Ctrl+C는 질문을 취소하고, Ctrl+Enter·Shift+Enter·Alt+Enter가 답변을 제출하지 않게 한다. 질문의 직접 입력은 기존 단일 줄 표시를 유지한다.
- 다음 Codex 갱신 때 다음 시험을 명시적으로 실행한다. 실제 모델과 로그인 상태를 사용한다.
  - `cargo test live_codex_question_catalog_matrix -- --ignored --nocapture`: 모든 페이지의 모델 목록에서 GPT-5.6·GPT-6 계열과 지원 추론 수준을 열거하고 작업 목록·질문 대기·마우스 선택·답변 전달을 검사한다.
  - `cargo test live_codex_question_ -- --ignored --nocapture --skip catalog_matrix --skip disconnect --test-threads=4`: 네 모델의 90초 무응답, 직접 입력 후 파일 생성, 취소 후 파일 미생성, 새 작업 재개와 이전 계획 모드 대화의 재접속을 검사한다.
- 연결 종료 전용 시험은 `cargo test live_codex_question_disconnect -- --ignored --nocapture`로 별도 실행한다.
- 1.8.4의 기본 시험 1,201개와 네 모델의 30초 대기는 통과했지만, 작업 목록 도구와 함께 쓰는 조합은 빠져 있었다. 이후 검증에서는 도구 조합과 모든 지원 추론 수준을 포함한다.

### 2026-09-09 재검증 결과

| 모델 | 검증한 추론 수준 | 결과 |
| --- | --- | --- |
| gpt-5.6-luna | low, medium, high, xhigh, max | 5개 조합 통과 |
| gpt-5.6-sol | low, medium, high, xhigh, max, ultra | 6개 조합 통과 |
| gpt-5.6-terra | low, medium, high, xhigh, max, ultra | 6개 조합 통과 |
| gpt-6-astra | low, medium, high, xhigh, max, ultra | 6개 조합 통과 |

- 설치된 0.153.4의 숨겨진 모델을 포함한 전체 목록을 확인했다. 대상은 네 모델·23개 조합이며, 작업 목록 갱신·10초 무응답 대기·마우스 선택·답변 전달을 모두 통과했다.
- 별도로 네 모델에서 90초 무응답 중 실행 없음, 직접 입력 후 파일 생성, 30초 후 취소와 새 작업 재개를 통과했다. Esc·Ctrl+C·번호·마우스로 질문을 취소했으며 취소한 작업의 파일은 생성되지 않았다.
- 이전 계획 모드 대화를 실제로 저장·종료·재접속한 후 작업 목록과 질문이 모두 작동했다. 네 모델 모두 답변 대기 중 연결을 종료해도 파일을 생성하지 않았다.
- 재검증 중 계획 모드의 작업 목록 도구 금지, Ctrl+C 무반응, 확인 키 반복과 보조 키 조합의 오제출, 연결 종료 후 질문 잔류를 수정했다. 서버가 이미 끝낸 질문에 중단 요청을 다시 보내지 않고, 주 대화와 곁가지 대화의 불가능한 입력을 함께 정리한다. 연결 종료로 전송하지 못한 답변과 작성 중인 내용은 기존 입력창 초안과 함께 보관한다.
- 일반 시험 1,208개를 통과했다. 업데이트 노트는 1.8.4와 같은 두 항목을 유지한다.

| 날짜 | 확인 Codex 버전 | 결과 | 비고 |
| --- | --- | --- | --- |
| 2026-10-07 | 0.160.1 | 호환 유지 | 0.155.0 기준 대비 제거는 `thread/rollback`뿐이고 추가 메서드는 `account/gatewayOAuth/*`다. `model/list` 기본 모델이 `gpt-6.1-sol`로 바뀌었다(공식 단가 $2/$10, 캐시 읽기 0.05배). 새 요금제 `promax`는 Codex 표시가 `Pro (Max)`이고 사용량 배수가 공개되지 않아 `plan_label`은 `Pro Max`로 표시한다. `Turn.error`가 "failed or interrupted"로 넓어졌지만 선택형 Guardian 차단 중단(#48796, `tooManyDenials`)에만 붙는다. 일반 중단에도 붙게 되면 `turn/completed`가 오류 블록을 띄우고 대기 입력 재개를 끄므로 `src/state.rs`를 함께 본다. 재개 기록은 이미 `thread/turns/list` 전체 페이지를 읽는다. 개발 중 기능 `instant_interrupt`를 실행 인자로 켠다(설정 파일 선언 우선). 끄면 답변 중 추가 입력이 답변 전체가 끝날 때까지 기다린다. 켜면 진행 중 답변이 끊기는데, 그 `agentMessage`에는 `item/completed`가 오지 않는다. 이어서 오는 추가 입력의 `userMessage` `item/started`에서 끊긴 답변을 확정해야 끊긴 글·추가 입력 카드·답 순서가 유지된다. 셸 명령 실행 중 추가 입력은 명령을 끊지 않고 끝난 뒤 반영되며, 추론 요약 중이면 추론 항목은 완료되고 그 뒤 답변 항목만 끊긴다. 실제 검증은 `cargo test live_codex_steer_cuts -- --ignored --nocapture`. 기준 스키마는 0.155.0 그대로다. |
| 2026-09-23 | 0.156.0 | 호환 유지 | 제거는 `thread/rollback`뿐이고 DevezVibe는 쓰지 않는다. 추가는 `rollout/compress`, 모델 `availableAccessPrograms`, 스레드 `disabledPluginIds`·`daybreakEnabled`, 재개 응답 `collaborationMode`, `mcpAppUi` 등이다. 턴마다 `collaborationMode`를 보내므로 재개 응답의 모드는 불필요하다. `personality`는 폐기 표시만 붙었고 보내지 않는다. `model/list`는 `includeHidden: false`라 모델 `hidden` 해석이 Codex 목록에 영향을 주지 않는다. 기준 스키마는 0.155.0 그대로다. |
| 2026-09-18 | 0.155.0 | 호환 유지 | 스키마 차이는 추가뿐이다. `thread/attachment/*`, `memory/status`, `userVerification/cancel`이 늘고 `FeedbackUploadResponse`에 프롬프트 해시 필드가 붙었다. 제거·변경된 기존 메서드와 알림은 없어 DevezVibe 사용 경로는 그대로다. 기준 스키마를 0.155.0으로 갱신했다. 첨부 API는 보존할 항목이 정해질 때 검토한다. |
| 2026-09-16 | 0.154.0 | 반영 완료 | DevezVibe가 쓰는 app-server 메서드는 모두 유지된다. 제거된 `codex mcp-server` 진입점은 app-server만 쓰므로 영향이 없다. 새 `turn/settings/update`로 진행 중인 턴의 모델·추론 수준을 바꾼다. 실험적 기능이라 거절될 수 있어 실패하면 기존대로 다음 요청부터 적용한다고 알린다. `account/rateLimits/read`의 `excludeResetCreditDetails`·`supportsLunaReserve` 인자는 미적용. |
| 2026-09-09 | 0.153.4 | 서브에이전트 요약 제약 확인 | app-server를 직접 구동해 확인했다. `gpt-5.3-codex-spark`는 `collabAgentToolCall(spawnAgent)`의 `prompt`에 평문 지시가 실려 행 요약에 쓸 수 있다. `gpt-5.6-sol`은 멀티에이전트 v2 런타임이어서 spawnAgent 항목이 오지 않고 `subAgentActivity`의 `agentPath`(`/root/<task_name>`)만 오며, message는 API 쪽에서만 복호화되는 암호문이고 `task_name`은 소문자·숫자·밑줄만 허용된다. 따라서 sol 계열은 행에 한국어 요약을 넣을 수 없어, 두 제공자 모두 행에는 작업이 드러나는 영문 이름(task_name·Agent name)과 경과 시간만 보이도록 통일하고 지침으로 이름 짓기를 요구한다. |
| 2026-08-13 | 0.147.0 | 반영 완료 | MCP 2026-07-28 프로토콜이 `features.mcp_2026_07_28` opt-in으로 추가돼 app-server 실행 시 `-c`로 켠다(사용자 config 선언이 있으면 존중). 이 opt-in은 Codex가 개발 중 기능 경고를 출력하게 하므로 같은 실행에 `suppress_unstable_features_warning=true`도 함께 넘긴다(사용자 config 선언이 있으면 존중). `initialize` capabilities는 `extensions`에 `openai/form`을 선언하도록 바뀌어 legacy alias와 함께 보낸다. `mcpServerStatus/list`의 `nextCursor`는 `limit: 100` 단일 조회로 계속 충분해 미적용. |
| 2026-07-29 | 0.146.0 | 호환 유지, 기능 반영 후보 확인 | `app-server generate-ts --experimental` 스키마와 현재 요청 경로를 대조했다. 세션 이름·고정과 유지형 사이드 대화는 적용 후보이며, Plugin 발행 기능은 필요 시 적용한다. |
| 2026-07-26 | 0.145.0 | 기준 설정 | DevezCLI 현 구현 기준 |
