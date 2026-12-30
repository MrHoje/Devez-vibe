# Antigravity 연결

Google Antigravity를 구독 로그인으로 쓰는 네 번째 provider다. 수정하지 않은 `agy` CLI를 `agy acp`로 띄우고 OpenCode와 같은 ACP 클라이언트(`src/open_code.rs`의 `AcpAgent`)로 통신한다. 아래 확인 결과는 2026-12-23, `agy` 1.6.3 기준이며 2026-12-27에 1.6.4로 다시 확인했다.

## 왜 SDK가 아니라 CLI인가

- Antigravity SDK는 Python이고 API 키·ADC 전용이라 구독 로그인을 쓸 수 없다.
- 약관은 `agy`를 그대로 감싸 쓰는 화면을 허용하고, 로그인 토큰을 밖으로 꺼내 쓰는 것은 금지한다. **Devez Vibe는 자격 증명을 읽거나 전달하지 않는다.** 로그인·로그아웃은 `agy login`·`agy logout`으로 안내만 한다.
- `acp` 하위 명령은 1.1.2에 없었다. 없으면 `agy update`를 안내한다.

## 파일 수정 승인

- 기본값에서는 작업 폴더 안 파일 수정을 묻지 않고 저장한다. `--settings`는 `acp`에 적용되지 않는다.
- `--gemini-dir <전용 폴더>` 안의 `antigravity-cli/settings.json`에 `permissions.ask: ["write_file(*)"]`를 넣으면 묻는다. 전용 폴더는 `%LOCALAPPDATA%\DevezVibe\antigravity`이며 사용자의 `~/.gemini`는 바꾸지 않는다. 로그인은 폴더가 달라도 유지된다.
- 이 설정을 쓰지 못하면 `agy`를 시작하지 않는다. 승인 없이 파일이 바뀌는 쪽보다 연결 실패가 낫다.
- 선택지는 한 번 허용과 거절뿐이다. "세션 동안 허용"은 화면에서 숨긴다. 거절하면 턴이 빈 답변으로 끝나고 다음 질문은 정상 동작한다.
- `toolPermission: strict`는 읽기까지 묻는다.

## 모델

- 2026-12-23 시험 계정(무료 요금제)에 `agy models`가 주는 모델은 Gemini Helium과 Gemini Hydrogen 두 가지이며, 각각 `low`·`medium`·`high`·`xhigh`를 고를 수 있다. 목록은 `agy`가 알려 주는 대로 쓰고 Devez Vibe가 빼거나 더하지 않는다. 유료 요금제의 목록은 확인하지 못했다.
- 색은 사용자가 고른 시안 B(`docs/안티그래비티-모델-색-시안.html`)를 따른다. Gemini Helium은 인디고, Gemini Hydrogen은 핑크이며 이름에 `Gemini`가 든 새 모델은 인디고로 보인다. 상태 줄과 `/model` 목록은 표시 이름으로 색을 정하므로, `agy`가 `Gemini`가 없는 이름을 주면 입력창 테두리만 인디고가 된다. 그런 모델이 나오면 색 기준을 다시 정한다.
- `/provider antigravity`의 첫 모델은 `gemini-helium`이고 기본 추론 수준은 목록의 가장 낮은 값(`low`)이다. 다른 provider처럼 `high`로 올리지 않는다.
- 대화를 다시 열면 `agy`는 쓰던 값이 아니라 기본값 `high`를 알려 준다. 그대로 받으면 비싸지므로 가장 낮은 수준에서 다시 시작한다(`session_effort`). 직전에 고른 모델과 추론 수준은 이어지지 않는다.
- 추론 수준의 설정 이름은 OpenCode의 `effort`가 아니라 `thought_level`이다.

## 다른 provider와 맞춘 화면

`agy`는 ACP 표준에 없는 `name`으로 도구를 알려 준다. 화면은 이 이름으로 Claude·Codex와 같은 모습을 만든다(`src/open_code.rs`).

| `agy` 도구 | 화면 |
|---|---|
| `update_steps` (`rawInput.steps`의 `title`·`status`) | Updated Plan. 도구 행은 숨긴다. OpenCode의 `todowrite`도 같다 |
| `ask_question` | 질문 창. 도구 행은 숨긴다 |
| `invoke_subagent` (`TypeName`·`Role`) | 하위 에이전트 행. 띄우자마자 완료로 오고 끝났다는 신호가 없어 턴이 끝날 때 거둔다. 하위 에이전트의 승인 요청은 원래 대화의 `sessionId`로 와서 승인 창에 그대로 보인다(`toolCallId` 앞에 하위 대화 id가 붙는다) |
| `search_web` | 웹 검색 행. OpenCode는 끝나면 제목이 `… Web Search: 검색어`로 바뀌므로 함께 인식한다 |
| `call_mcp_tool` (`ServerName`·`ToolName`·`Arguments`) | MCP 행. 결과 본문은 `agy`가 보내지 않는다 |
| `read_file` 중 `antigravity-cli/mcp/` 아래 | 숨긴다. MCP 도구를 부르기 전에 도구 설명을 읽는 내부 동작이다 |

- 명령 출력에는 `Command exited with code …`와 `Command output:` 머리말이 붙어 온다. 뒤의 실제 출력만 보인다.
- **질문은 앱과 같은 `clientCapabilities`로 시험한다.** `elicitation.form`을 알리면 `q1`과 직접 입력 칸 `q1_other`를 짝지은 양식(`elicitation/create`)으로 묻고 답을 기다린다. 알리지 않으면 질문을 글로 보내고 턴을 끝낸다. 처음에 이 기능 없이 시험해 필요 없는 우회 처리를 만들었다가 지웠다.
- 질문 중 `Esc`는 `session/cancel`로 턴을 끝낸다. 거절(`decline`)이나 빈 답도 턴이 정상으로 이어진다.

## 지침과 크롬 도구

- 공통 지침은 `session/new`·`session/load`·`session/fork`의 `_meta.antigravity.systemPrompt.append`로 한 번만 준다. 다시 열 때 새 값으로 바뀐다. 역할, 지식, 응답 언어는 매 턴 보낸다. 작업 목록 도구 이름은 `update_plan` 대신 `update_steps`로 바꿔 넣는다.
- 공유 크롬 창은 `mcpServers`에 `devez-chrome`으로 넘긴다. OpenCode는 사용자가 자기 설정으로 MCP를 관리하므로 크롬 창은 넘기지 않고, Windows에서 화면 조작 도구 `devez-computer`만 넘긴다.
- `devez-chrome` 호출의 승인 요청은 Claude·Codex처럼 앱이 바로 허용한다. `agy` 설정의 `permissions.allow: ["mcp(서버/*)"]`는 `data:` 같은 주소를 여는 `execute_url` 확인까지는 막지 못해 쓰지 않는다. `mcp(서버)`나 `mcp(서버:*)` 표기는 듣지 않는다.
- `agy`는 작업 폴더의 `AGENTS.md`는 읽고 `CLAUDE.md`는 읽지 않는다.

## 이전 버전과 함께 쓰는 파일

`session-routes.json`과 `provider.toml`은 실행 중인 이전 버전도 읽는다. 이전 버전은 모르는 런타임 이름이 하나라도 있으면 `session-routes.json` 전체를 읽지 못하고, `antigravity:` 모델을 Codex 모델로 해석한다. 그래서 다음을 지킨다.

- 경로 파일에는 `Antigravity`를 쓰지 않는다(`stored_route`). 대화 id를 `agy_<세션 id>`로 만들어 `-r`이 기록 없이도 찾는다.
- 공용 기본 모델로는 저장하지 않고 `antigravity_default_model`에만 저장한다.

## 단축어

`/p`나 `/provider` 뒤에 `anti`·`agy`를 써도 전환된다. `/p`처럼 도움말, 사용법, 제안 목록에는 싣지 않는다(사용자 요청).

## 현재 제한

- `/resume` 목록은 Antigravity가 켜져 있을 때만 나온다. 꺼진 상태에서는 `/status`에 보이던 대화 id로 `dvz -r agy_…`를 실행한다.
- 다른 provider로 시작해 Antigravity로 옮긴 대화는 다시 열면 원래 provider로 이어진다.
- 사용량 표시, 사용자 MCP 서버·플러그인·스킬 관리, 이름 바꾸기, 진행 중 추가 지시는 지원하지 않는다.
- Pro·Ultra 구독의 한도 차감은 확인하지 못했다. 시험 계정은 무료 요금제였다.

## 다시 확인하는 방법

실제 화면은 [Windows 호스트 통합 주의사항](Windows-호스트-통합-주의.md)의 ConPTY 절차로 확인한다. 작업 트리에서는 `DEVEZ_VIBE_CLAUDE_BRIDGE`로 원래 저장소의 브리지를 가리켜야 Claude 연결 오류가 화면을 덮지 않는다.

`cargo test live_antigravity -- --ignored --nocapture`가 가장 저렴한 조합으로 승인 거절·허용, 재개 뒤 문맥 유지를 실제로 확인한다. 질문 세 번만큼 한도를 쓴다.

무료 요금제의 한도는 작다. 2026-12-23에 짧은 호출을 수십 번 하자 `Individual quota reached … Resets in 163h` 오류가 났고, 몇 분 뒤 짧은 질문에는 다시 답했다. 화면만 확인할 때는 앱과 `agy` 사이의 원본을 한 번 기록해 두고 재생하면 한도를 쓰지 않는다. 남은 주간 한도는 `agy usage`로 모델 호출 없이 본다.

## 버전별 확인

### 2026-12-27 `agy` 1.6.4, 코드 변경 없음

- 변경 이력은 `agy changelog`, 최신 여부는 `agy update`로 확인한다. 1.6.4가 최신 정식이다.
- 변경 이력에서 `agy acp`와 겹치는 것은 네 가지다. `session/list`가 1.6.4부터 만든 `-p` 실행 기록을 빼서 `/resume` 목록에 섞이지 않는다. 권한 확인 뒤 `ask_question`이 멈추던 문제가 고쳐졌다. 하위 에이전트 중첩 한도가 10에서 5로 줄었다. MCP 도구 인자에 끼어들던 `toolSummary`가 빠졌다.
- 모델 두 가지와 `thought_level` 기본값 `high`, 명령 출력 머리말, 호출마다 작업 폴더에서 새로 시작하는 셸은 이전과 같다. 기본 하위 에이전트(`self`)에는 `ask_question`이 없어 하위 에이전트가 직접 묻는 경우는 확인하지 못했다.
- 검증: 실제 `live_antigravity_asks_before_writing_and_resumes` 통과. 이 시험과 원본 통신 확인 세 턴을 마친 뒤 주간 한도는 82% 남았다.
