# 크롬 작업 창 로그인과 프로필 관리 (Claude, Codex)

## 공유 크롬 창 (1.11.91부터, Windows)

윈도우에서 Claude, Codex, Antigravity가 전용 크롬 창과 저장된 로그인을 함께 쓴다. Antigravity에 넘기는 방법은 [Antigravity 연결](Antigravity-연결.md)에 있다. 이 절은 현재 동작을 설명한다. 아래의 원본·복사본 절에는 예전 로컬 실행기 동작을 기록했다.

| 구성 요소 | 동작 |
|---|---|
| 전용 프로필 | `%LOCALAPPDATA%\DevezVibe\chrome-profile` 하나를 모든 세션이 쓴다. 사용자 개인 크롬, 예전 원본(`%LOCALAPPDATA%\devez-chrome\master`), `chrome-devtools-mcp` 기본 프로필(`~/.cache/chrome-devtools-mcp/chrome-profile`)의 로그인은 옮겨 오지 않는다. 처음 쓸 때 그 창에서 한 번 로그인한다. |
| 세션의 크롬 MCP | 중계 명령 `dvz chrome-mcp --launcher <파이프>`가 `npx --yes --package chrome-devtools-mcp@1.12.0 -- node`로 제품에 포함된 `bridge/chrome-mcp.mjs`를 실행한다. 어댑터는 해당 자식 프로세스에서만 고정 버전의 탭 처리를 조정한다. 매 `tools/call` 직전에 본 프로세스가 창을 확인하고 활동을 기록한다. 실행 오류는 해당 호출에 반환한다. [실행](../src/chrome.rs#L565), [중계](../src/chrome.rs#L640), [어댑터](../npm/bridge/chrome-mcp.mjs) |
| 크롬 실행 | 본 프로세스가 이름 있는 파이프(`\\.\pipe\devez-chrome-<pid>`)에서 `launch` 요청을 받아 세션 작업 개체 밖에 크롬을 띄운다. 파이프를 만들 수 없으면 초기화 오류를 알리고 `--launcher unavailable`로 중계 시작을 막는다. 실행 중 파이프가 끊겨도 세션 안에서 새 창을 띄우지 않는다. 직접 실행은 `--launcher`를 생략한 수동 호출에만 허용한다. 이때 중계가 본 프로세스의 종료 처리도 맡는다. 프로필이 잠겼는데 정상 포트가 없으면 종료 중인 크롬을 최대 5초 기다린 뒤 오류를 알린다. [실행기](../src/chrome.rs#L232), [실행 요청](../src/chrome.rs#L549), [사용 중 판별](../src/chrome.rs#L211) |
| 시작과 탭 | 크롬에 `--no-startup-window`를 넘겨 시작 탭을 만들지 않는다. 첫 `new_page`가 작업 주소로 창을 연다. 두 번째 세션도 같은 창에 자기 작업 탭을 연다. `list_pages`만 호출하면 탭이 없을 수 있다. 전용 프로필의 창 위치만 초기화해 이전 실행에서 바꾼 창 크기를 복원하지 않는다. [실행 인자](../src/chrome.rs#L50), [실행](../src/chrome.rs#L158), [창 위치](../src/chrome.rs#L218) |
| 재연결과 탭 번호 | 이전에는 중계가 재시작하면 탭 번호를 1부터 다시 매겨 이전 번호가 다른 세션의 탭을 가리킬 수 있었다. 새 중계는 난수로 정한 시작 번호부터 각 탭에 번호를 부여한다. 조회하지 않은 임시 번호와 이전 연결의 번호는 오류로 거절한다. 두 제공자 모두 재연결 뒤 `list_pages`로 주소와 새 번호를 확인한다. [번호 지정과 검증](../npm/bridge/chrome-mcp.mjs#L72) |
| 연결과 종료 | 재사용과 종료 전에 `DevToolsActivePort`의 포트와 브라우저 경로를 `/json/version`의 `webSocketDebuggerUrl` 전체와 대조한다. 각 본 프로세스는 `chrome-users.lock`의 공유 잠금을 유지한다. 종료 시 `chrome-launch.lock` 안에서 자기 잠금을 반납하고 단독 잠금을 확보한 마지막 프로세스만 종료를 요청한다. 콘솔 닫기 신호도 같은 경로를 거친다. [소유 확인](../src/chrome.rs#L114), [등록과 반납](../src/chrome.rs#L352), [콘솔 이벤트](../src/chrome.rs#L305), [호출 위치](../src/main.rs#L234) |
| 미저장 확인 | 기존 `/json/close` 호출이 미저장 확인을 생략해서 유휴 종료와 마지막 종료에 `Page.close`를 쓴다. 사이트가 `beforeunload`로 확인을 요청하면 강제 종료하지 않는다. 2초 후에도 탭이 남으면 알리고 유휴 시간을 다시 센다. 마지막 본 프로세스가 끝나면 숨은 `dvz chrome-cleanup`이 같은 브라우저에 한해 탭이 모두 닫힌 뒤 포트를 정리한다. 다른 본 프로세스가 등록되거나 브라우저가 바뀌면 정리를 맡기고 끝난다. [페이지 종료](../src/chrome.rs#L392), [확인 대기 후 정리](../src/chrome.rs#L434) |
| 마지막 탭 닫기 | 세션의 `close_page`와 접속 실패 정리는 같은 탭 객체에 `runBeforeUnload: true`로 닫기를 요청한다. 마지막 탭도 닫을 수 있고 확인창이 남으면 오류로 알린다. 오류 페이지 전환 중 일시적으로 문서가 분리되면 같은 탭에만 짧게 재시도한다. 창 없이 시작한 크롬은 마지막 탭을 닫아도 포트를 유지하므로, 빈 상태를 확인한 뒤 `Browser.close`를 보낸다. 사용자가 직접 마지막 탭을 닫거나 목록만 조회했다면 첫 요청 후 5초 유예와 점검 주기를 포함해 통상 10초 이내에 정리된다. [탭 닫기](../npm/bridge/chrome-mcp.mjs#L21), [빈 창 점검](../src/chrome.rs#L285), [종료 요청](../src/chrome.rs#L461) |
| 유휴 종료 | 전용 프로필 옆의 `chrome-activity`에 마지막 도구 호출 시각을 기록한다. 본 프로세스는 크롬 프로필을 사용하는 동안 5초마다 점검한다. 맨 앞 창이 `chrome-pid`에 기록한 크롬의 창이면 `GetLastInputInfo`로 확인한 마지막 입력 시각과 기록 시각 중 더 최근 것을 쓴다. 점검 시각으로 갱신하면 30분 뒤에도 다시 30분을 기다리는 문제가 생긴다. 마지막 활동부터 30분이 지난 첫 점검에서 창을 닫는다. 기록이 없으면 첫 점검부터 잰다. 도구 호출과 유휴 종료는 같은 잠금을 사용하므로 종료 중 요청은 창이 닫힌 뒤 새 창에 전달된다. [실행과 활동 기록](../src/chrome.rs#L132), [입력 확인](../src/chrome.rs#L256), [유휴 판단](../src/chrome.rs#L272) |
| Codex 주입 | 크롬 등록이 없으면 `devez-chrome`을 넣는다. 직접 설치 또는 `npx` 실행에서 패키지와 옵션이 분리된 경우만 판별한다. 기본 프로필 옵션과 표시 인자만 쓰는 등록은 세션에서 실행 명령을 교체하고 시작 제한 시간을 최소 120초로 둔다. 비활성 등록에도 명령을 준비하되 켜지 않는다. 세션 중 사용자가 켜면 같은 공유 창으로 연결된다. 한 줄 셸 명령과 별도 실행기를 변경하지 않는다. 이런 등록이 남으면 아래 "공유 창이 아닌 크롬" 행의 탭 규칙만 더한다. 재개·분기와 앱 서버 재시작 뒤 자동 재개도 같은 함수를 거친다. 다만 분기와 자동 재개는 Codex 지침을 다시 보내지 않아 탭 규칙이 새로 붙지 않는다. [판별](../src/app_server.rs#L698), [주입](../src/app_server.rs#L753) |
| Codex 자동 등록 전환 | 자동으로 추가한 서버는 `/mcp`에서 전환할 때 Devez Vibe의 `settings.toml`에 `codex_default_chrome`을 쓴다. 순정 설정에 실행 명령 없이 `enabled`만 써서 발생하던 `invalid transport` 오류를 막는다. 끄면 기존 중계의 도구 호출도 차단한다. 꺼진 상태로 시작했다면 다시 켰을 때 `Next session`을 표시하고 새 세션부터 연결한다. 같은 이름의 사용자 등록은 기존 Codex 방식으로 전환한다. [화면 처리](../src/main.rs#L4090), [표시](../src/app_server.rs#L735), [호출 확인](../src/chrome.rs#L628) |
| 설정 오류 | 설정 파일이나 키가 처음부터 없을 때만 기본값을 적용한다. 파일 읽기나 TOML 해석에 실패하거나 값이 올바르지 않으면 자동 크롬을 끈 상태로 처리한다. 공통 저장 함수는 파일을 잠그고 다른 값이 보존되는지 확인한 뒤 임시 파일로 교체한다. 원본이 손상됐다면 변경하지 않는다. [활성 판정](../src/chrome.rs#L34), [파일 읽기](../src/state.rs#L21691), [저장](../src/state.rs#L22153) |
| Claude 주입 | 본 프로세스가 브리지에 `DEVEZ_CHROME_MCP`로 실행 명령을 넘긴다. 브리지의 `chromeOptions`와 `chromeServers`는 Codex와 같은 규칙으로 user·local 등록을 같은 이름의 SDK 서버로 대체한다. 크롬 등록이 하나도 없으면 `devez-chrome`을 더한다. `.mcp.json` 이름은 건드리지 않고, 그 이름이 크롬이면 기본 서버도 더하지 않는다. 공유 서버로 바꾸지 않은 크롬 서버 이름은 `separate`로 함께 돌려준다. [브리지](../npm/bridge/claude-agent-sdk-bridge.mjs#L887), [환경 변수](../src/claude.rs#L188) |
| 지침 | 두 제공자 모두 첫 `new_page` 호출에 작업 주소를 직접 넘긴다. 기존 탭을 선점하지 않고 자기가 연 탭만 다룬다. 크기 검사는 `emulate`로 한다. 공유 창을 바꾸는 `resize_page`와 공유 로그인을 사용하지 않는 `isolatedContext`는 피한다. `isolatedContext`는 컨텍스트마다 창을 새로 띄우므로, 1.11.99 다음 배포분부터 중계가 도구 설명에서 빼고 호출도 오류로 거절한다. [차단](../npm/bridge/chrome-mcp.mjs#L61), [Codex 지침](../src/main.rs#L5959), [Claude 지침](../src/main.rs#L5992) |
| 공유 창이 아닌 크롬 | 별도 실행기, 자체 프로필, `--isolated`, 기존 크롬 연결 등록과 공유 서버가 없을 때의 대체 서버는 `chrome-devtools-mcp`가 직접 크롬을 띄우거나 기존 크롬에 붙는다. 직접 띄운 크롬은 about:blank 시작 탭으로 열리므로 위 지침대로 `new_page`를 쓰면 빈 탭이 남는다. 세션이 실제로 실행할 명령이 공유 창 명령과 다른 크롬 서버가 있으면, 그 이름을 넣은 `SEPARATE_CHROME_RULE` 한 줄을 브라우저 규칙 바로 뒤에 더한다. 그 서버에서는 `new_page`를 부를 때마다 먼저 `list_pages`를 부르고, 탭이 about:blank 하나뿐이면 그 탭에 `navigate_page`로 연다. 세션 중에 창을 닫으면 다음 호출이 크롬을 about:blank 탭과 함께 다시 띄우므로 첫 호출에만 확인하지 않는다. 예외는 이 빈 탭뿐이고, 자기가 연 탭만 다루는 규칙 등 위 탭 규칙은 그대로다. 기존 크롬에 붙은 경우 탭이 여럿이면 그대로 `new_page`를 쓴다. 서버 이름은 영문, 숫자, `.`, `_`, `-`로 된 1~64자만 넣는다. 내려받은 저장소의 `.mcp.json`이 줄바꿈이 든 이름으로 시스템 지침에 지시문을 끼워 넣지 못하게 하려는 것이다. 걸러져 남은 이름이 없으면 규칙을 더하지 않으므로, 그런 이름의 서버만 쓰는 세션에는 빈 탭이 남을 수 있다. Codex는 `add_chrome_for_thread`가 개발자 지침에 넣는다. 꺼진 등록(`enabled = false`)은 빼고, 모델 기록이 없어 등록을 바꾸지 않는 저장 스레드에도 넣으며, 요청이 크롬 설정을 직접 정한 경우에는 넣지 않는다. Claude는 본 프로세스가 `separateChromeRule`로 넘긴 문구를 브리지 `withSeparateChromeRule`이 시스템 지침에 넣어 한국어 규칙이 끝에 남는다. Claude는 프로젝트에서 끈 서버와 승인 전 `.mcp.json` 서버도 이름에 올릴 수 있다. Codex 분기 요청과 앱 서버 재시작 뒤 자동 재개는 Codex 지침을 다시 보내지 않아 기록된 지침을 이어받으므로, 규칙이 생기기 전 스레드는 다시 열어야 적용된다. 판별은 스레드 시작과 재개 때만 하므로 세션 중에 `/mcp`로 켠 Codex 별도 서버에는 규칙이 붙지 않는다. 플러그인이나 관리형 설정으로 들어온 크롬 서버는 판별 대상이 아니다. [문구](../src/main.rs#L6011), [Codex 판별](../src/app_server.rs#L830), [Codex 삽입](../src/app_server.rs#L872), [Claude 판별](../npm/bridge/claude-agent-sdk-bridge.mjs#L887), [Claude 삽입](../npm/bridge/claude-agent-sdk-bridge.mjs#L937) |

- **보안** 공유 창을 쓰는 동안 `127.0.0.1`의 인증 없는 디버깅 포트가 열린다. 같은 PC에서 실행 중인 다른 프로그램도 공유 창과 로그인에 접근할 수 있다. 브라우저 주소 대조는 다른 창을 잘못 닫는 문제를 막기 위한 검사다. 외부 프로그램의 연결을 인증하는 기능은 없다. 미저장 확인을 기다리는 동안 포트가 열려 있다. 본 프로세스를 강제 종료하면 창이 보이지 않아도 포트가 남을 수 있다. 개인 크롬과는 프로필이 분리돼 있다. 파이프는 원격 클라이언트를 거부한다. 배포 전 사용자에게 같은 PC의 다른 프로그램이 접근할 수 있다는 점과 강제 종료 때 포트가 남는 경우를 안내했다.

- **알려진 한계** 세션마다 탭 번호가 달라도 공유 창의 탭 목록과 로그인은 공유한다. 기존 번호의 오용은 차단하지만 접근 권한을 분리하는 기능은 아니다. 사이트가 나가기 확인을 제공하지 않으면 브라우저가 미저장 여부를 판단할 수 없다. 윈도우 전용이며 플러그인 제공 크롬 MCP와 기본 서버가 함께 표시될 수 있다. 크롬 MCP를 갱신할 때는 `McpContext`의 탭 처리, `StdioServerTransport`의 도구 설명과 버전 검사를 함께 점검하고 `cargo build` 후 `node scripts/test-chrome-tabs.mjs`를 실행한다.

### 검증 기록 (2026-12-19)

| 근거 | 결과 | 한계 |
|---|---|---|
| 전제 실측 | 전용 프로필 크롬을 디버깅 포트로 띄우자 `chrome-devtools-mcp` 1.12.0 두 개가 동시에 붙었다. 한쪽은 Cloudflare 로그인 화면을 확인 오류 없이 열었고(`navigator.webdriver` `false`), 다른 쪽은 새 탭을 열었으며 서로의 탭이 보였다. MCP를 강제 종료해도 크롬은 남았다. `/json/close`로 탭을 모두 닫자 크롬이 정상 종료했고, 다시 띄운 크롬에 쿠키가 남았다. `--no-startup-window`는 창을 다 닫아도 포트를 연 채 남았다. | |
| `dvz chrome-mcp` 두 세션 | 임시 `LOCALAPPDATA`로 첫 `list_pages`에서 크롬이 떴다(`--enable-automation` 없음). 두 세션이 같은 창을 쓰고 Cloudflare 확인 오류가 없었다. 크롬을 강제로 닫아도 다음 호출에서 다시 떴다. | 첫 구현 기준이며, 이후 중계를 고친 뒤에는 실시간 시험으로 다시 확인했다. |
| 초기 구현의 작업 개체 종료와 마지막 종료 | 실시간 시험 `live_shared_chrome_outlives_the_session_that_started_it`는 본 프로세스처럼 `serve_launcher`와 `mcp_server` 인자를 쓴다. 첫 탭이 안내 페이지였고, 실행 중 `lockfile`을 사용 중으로 판별했다. KILL_ON_JOB_CLOSE 작업 개체 안의 세션이 실행을 요청한 뒤 그 작업 개체를 닫자 중계는 끝났지만 크롬은 남았다. 다음 세션이 같은 포트에 붙었고, `close_when_last`로 크롬이 닫혔다. | |
| 로그인 유지 | 쿠키를 저장한 뒤 크롬을 정상 종료(창 닫기와 같은 `WM_CLOSE`)하고 다시 호출하자, 새로 뜬 크롬에 쿠키가 남아 있었다. | |
| Codex 실제 턴 | 실제 Codex 0.179.0에서 사용자 `chrome-devtools` 등록의 `command`, `args`를 `dvz chrome-mcp`로 바꾸자 승인 요청 없이 `list_pages`와 `navigate_page`가 성공했고, 답은 "Example Domain"이었다. | 첫 구현 기준이다. 첫 실행에서 `navigate_page`가 한 번 실패했다가 재시도에 성공했고, 인자를 기록한 재실행에서는 실패가 없었다. 원인은 미확인이다. 승인을 자동 수락하는 검사 스크립트는 자동 모드에서 차단돼 기본 권한으로 돌렸다. |
| Claude 연결 | 실제 사용자 설정과 수정한 브리지에서 `chrome-devtools`가 출처 `dynamic`, 연결됨, 도구 32개로 떴다. `devez-computer`도 함께 있었다. | 모델 턴은 돌리지 않았다. |
| 독립 검토 1차 | 판정 "수정 필요". 다음 지적을 모두 반영했다. 하위 서버가 끝나도 중계가 출력을 닫지 않아 클라이언트가 멈추던 문제(가짜 서버로 재현됨), dvz 종료 뒤에도 디버깅 포트가 남던 문제, 파이프 실패 시 조용히 세션 안에서 띄우던 문제, 공유 창의 `resize_page`와 시작 탭 경쟁, dvz 둘의 동시 실행 경쟁, `npx.exe` 환경, 대체된 Codex 등록의 시작 제한 시간, 의미 없던 시험 단언이다. | |
| 독립 검토 2차 | 판정 "수정 필요". 1차 결함은 실행으로 해결이 확인됐다(가짜 npx 재현에서 서버 실패와 중단 모두 즉시 EOF와 종료, 없는 파이프는 오류 응답). 남은 지적을 반영했다. 터미널 창을 닫는 종료 경로에서 크롬이 닫히지 않던 문제, 남은 포트 파일로 다른 브라우저를 닫을 수 있던 문제, 막 닫힌 창에 대한 잘못된 오류, 비 Windows 경고다. 노출 범위의 사용자 수용은 배포 전에 받는다. | 실제 콘솔 창을 닫아 이벤트가 오는 과정은 재현하지 않았다. 처리 함수를 직접 불러 실제 크롬이 닫히는 것을 확인했다. |
| 초기 구현의 유휴 종료 | 가짜 디버깅 서버로 세 경우를 확인했다. 기록이 없으면 시각만 남기고, 5분 전 기록이면 그대로 두고, 31분 전 기록이면 탭을 모두 닫는다(`the_window_closes_only_after_half_an_hour_without_a_tool_call`). 사용자가 쓰는 맨 앞 창이면 닫지 않고 시각을 갱신하는지도 검사한다. 실시간 시험에서는 실제 크롬으로 확인했다. 최근 활동이면 유지되고, 31분 전 기록이면 닫히며, 다음 호출에서 안내 탭과 함께 다시 뜬다. | 맨 앞 창 검사는 시험 실행 시점에 누가 이 PC를 쓰고 있을 때만 확인된다. |
| 초기 자동 검사 | Rust 1,804개 통과(유휴 종료 시험 포함), 39개 기본 제외. 이전 회차 기록: `only_this_profiles_chrome_is_closed`는 브라우저 ID가 다르면 닫기 요청을 보내지 않는지 검사한다. 가짜 HTTP 서버가 요청 헤더를 다 읽지 않으면 Windows가 연결을 끊어 간헐 실패가 났고, 서버 쪽을 고쳐 6회 반복 통과했다. 실시간 시험은 콘솔 창 닫기 처리 함수로 크롬을 닫는다. 그 밖의 새 시험은 다음을 검사한다. 서버가 끝나면 조용한 클라이언트 앞에서도 중계가 끝나는지(`the_relay_ends_with_its_server_while_the_client_waits`), 크롬을 못 띄운 도구 호출에 오류로 답하고 나머지는 전달하는지, 바로 끊긴 클라이언트 뒤에도 파이프가 계속 답하는지, 다른 dvz 파이프만 세는지, 안내 페이지 주소다. 브리지 `--self-test`도 통과했다. | dvz 전체 화면을 띄운 실행은 하지 않았다. |
| 검수 9건 수정 후 재검증 | 실제 크롬에서 두 본 프로세스 동시 종료를 세 번 반복해 크롬과 포트가 모두 닫혔다. 유휴 종료와 겹친 첫 호출은 새 창으로 이어졌고 시험 쿠키가 남았다. 다른 서버가 재사용한 포트도 구분했다. 모의 시험으로 30분 경계, 빈 경로, 파이프 생성 실패를 검사했다. 실제 Codex와 Claude의 기본·사용자 등록, 비활성 등록과 재연결을 확인했다. Codex는 앱 서버 재시작 후 재개·분기와 터미널 `/mcp` 전환도 확인했다. | 유휴 시간은 모의했다. 외부 계정 로그인 제출과 모델 턴은 시험하지 않았다. |
| 시작 탭 제거 후 검증 | 실제 크롬에서 목록 조회만 했을 때 탭 0개, 첫 작업 탭 1개, 동시 작업 탭 2개였다. `Browser.getWindowForTarget`으로 같은 창임을 확인했다. 실제 Codex 두 스레드에서도 동일했다. 마지막 탭을 직접 닫은 뒤와 유휴 종료, 본 프로세스 동시 종료 때 디버깅 포트가 닫혔다. 유휴 종료 중 첫 요청으로 연 창에도 작업 탭만 하나 있었고 시험 쿠키가 남았다. [실시간 시험](../src/chrome.rs#L960) | 네트워크로 페이지를 로드하는 중의 순간적인 화면 변화는 측정하지 않았다. |
| 추가 검수 6건 수정 후 | 실제 크롬에서 편집 중인 탭의 종료를 취소하자 내용이 남았다. 종료 확인 후 나중에 저장하고 닫아도 포트가 닫혔다. Codex 서버를 껐다 켜면 이전 번호는 거절되고 새 번호로 같은 문서를 읽었다. 접속 오류와 재시도 12회에서 오류 탭이 남지 않았다. 잘못된 UTF-8 파일로 `/mcp`를 전환해도 다른 설정은 보존됐고 자동 등록과 기존 호출 모두 차단됐다. Rust 기본 1,808개와 실제 크롬 수명 시험, [탭 회귀 시험](../scripts/test-chrome-tabs.mjs), Claude 브리지 자체 검사가 통과했다. | 유휴 시간은 모의했으며 외부 계정 로그인 제출과 모델 턴은 시험하지 않았다. |

2026-12-19 재확인 결과 이 PC에는 아래의 전용 실행기 폴더(`%LOCALAPPDATA%\devez-chrome`)가 없었다. Claude와 Codex 모두 `chrome-devtools`라는 이름의 `npx -y chrome-devtools-mcp@latest` 등록을 인자 없이 사용했다. 누가 언제 바꿨는지는 확인하지 못했다. 원본·복사본 절은 실행기를 다시 설치했을 때를 위한 기록이다. 1.11.90까지의 동작은 [설정 우선순위와 버전 차이](#설정-우선순위와-버전-차이)를 본다. 2026-12-21에는 실행기 폴더가 다시 있었고 Claude `chrome-devtools`와 Codex `devez-chrome`이 모두 `node launch.mjs`로 등록돼 있어, 원본과 복사본 절이 이 PC에 다시 해당했다. 이 등록이 띄우는 크롬의 빈 탭은 [2026-12-21 검증 기록](#검증-기록-2026-12-21-공유-창이-아닌-크롬의-빈-탭)을 본다. 2026-12-22에는 두 등록에서 실행기를 빼고 공유 창으로 옮겼으므로, 원본과 복사본 절은 다시 과거 기록이다. 전환 내용과 되돌리는 방법은 [2026-12-22 검증 기록](#검증-기록-2026-12-22-이-pc를-공유-창으로-전환)을 본다.

확인일은 2026-12-18이다. 이 PC의 Windows 사용자 환경에서는 Claude와 Codex가 같은 전용 원본에 저장한 로그인을 각자 별도 창에서 사용한다. 원본은 한 곳에서 관리하고 작업 중 생긴 변경은 각 복사본에만 남는다. 적용 단위는 **크롬 MCP 서버를 새로 시작하는 시점**이다.

## 로그인 추가와 갱신

원본에 로그인한 사이트는 이 설정을 쓰는 두 제공자의 새 작업 세션 모두에서 접근할 수 있다. 사용자가 이 PC에서 두 제공자가 같은 원본을 쓰도록 선택했다. 평소 쓰는 개인 크롬과 ChatGPT 데스크톱 앱의 로그인은 각각 별도로 관리한다.

1. 아래 명령으로 전용 원본 창을 연다. 다른 사이트를 추가할 때는 마지막 주소를 해당 사이트의 공식 로그인 주소로 바꾼다.

   ```powershell
   node "$env:LOCALAPPDATA\devez-chrome\launch.mjs" --login https://dash.cloudflare.com/login
   ```

2. 사용자가 그 창에서 직접 로그인하고 필요한 인증을 마친다. 대상 계정의 홈이 열렸는지 확인한 뒤 원본 프로필을 사용하는 모든 창을 닫는다.
3. 명령이 끝나고 원본의 `lockfile`이 사라졌는지 확인한다. 관리자 권한에서 시작한 크롬은 일반 권한으로 다시 실행될 수 있어 실행기는 최초 프로세스의 종료 대신 잠금을 관찰한다. 잠금이 생기기까지 최대 30초를 기다리므로 종료 문구만으로 로그인 성공을 판단할 수 없다.
4. 새 Claude 또는 Codex 세션에서 크롬을 열고 대시보드로 이동한다. 기존 MCP가 살아 있으면 새 탭을 열어도 예전 복사본을 쓴다. 원본 갱신 뒤에는 새 MCP로 확인한다.
5. 사이트가 Cloudflare라면 계정 홈 주소와 도메인, Workers 등 계정 메뉴가 함께 보이면 로그인 유지가 확인된다. 로그인 폼이나 인증 화면이 보이면 해당 단계가 남은 것이다.

작업 창에서 추가한 로그인은 원본에 저장되지 않는다. 원본에서 로그아웃해도 이미 만든 복사본의 파일은 갱신되지 않는다. 사이트가 서버에서 세션을 만료시키면 기존 창도 다시 인증해야 할 수 있다.

## 설정 우선순위와 버전 차이

| 대상 | 설정 위치와 실행 방식 | 새 창의 시작 상태 |
|---|---|---|
| 배포 기본값 1.11.86 | 코드 변경 `c480850`, 출시 `89d8536`. Windows Codex에서 `--isolated` 사용 | 빈 임시 프로필을 사용해 동시 실행 충돌과 이전 창 크기 재사용을 줄였다. |
| 배포 기본값 1.11.87 | 출시 `823c419`. 기본 `devez-chrome`에 자동화 안내 및 경고 표시 관련 크롬 인자 3개를 추가했다. | 세션별 빈 임시 프로필을 유지한다. 전용 원본 복사 기능은 이 PC의 로컬 설정에 있다. |
| 배포 기본값 1.11.90 | 출시 `ddae547`. Codex는 스레드 요청의 `config`에 `mcp_servers.<이름>.args`를 넣는다. Claude 브리지는 같은 이름의 SDK `mcpServers` 항목을 넘긴다. 두 경우 모두 사용자가 직접 등록한 `chrome-devtools-mcp`에 표시 관련 인자 3개를 붙인다. | 사용자 등록의 나머지 설정은 그대로 유지한다. 설정 파일은 바꾸지 않으므로 순정 Claude Code와 Codex에는 적용되지 않는다. |
| 이 PC의 Claude | 사용자 파일 `%USERPROFILE%\.claude.json`의 `mcpServers.chrome-devtools`. 2026-12-18 기록에서는 실행 명령이 `node`, 첫 인자가 아래 실행기였다. 2026-12-19에는 `npx -y chrome-devtools-mcp@latest`였다. 2026-12-22부터는 같은 `npx` 명령에 표시 관련 인자 3개를 붙인 등록이다. | 2026-12-22부터 Devez Vibe에서 공유 창을 쓴다. 그 전에는 원본 복사본을 썼다. 패키지는 `chrome-devtools-mcp@latest`로 시험 당시 1.17.0이었다. 크롬 표시 관련 인자 3개가 있다. |
| 이 PC의 Codex | 사용자 파일 `%USERPROFILE%\.codex\config.toml`. 2026-12-18 기록에서는 `[mcp_servers.devez-chrome]`의 실행 명령이 `node`, 첫 인자가 같은 실행기였다. 2026-12-19에는 그 항목이 없었고 `[mcp_servers.chrome-devtools]`가 `npx -y chrome-devtools-mcp@latest`로 등록돼 있었다. 2026-12-22부터는 `devez-chrome`이 `npx --yes chrome-devtools-mcp@1.12.0`으로 시작한다. | 2026-12-22부터 Devez Vibe에서 공유 창을 쓴다. 그 전에는 원본 복사본을 썼다. 패키지는 `chrome-devtools-mcp@1.12.0`으로 고정했다. 배포 기본값의 표시 관련 인자 3개는 2026-12-18에 이 로컬 설정에도 넣었다. |

공통 실행기는 `%LOCALAPPDATA%\devez-chrome\launch.mjs`이고 바로 옆의 `master`가 원본이다. 양쪽 설정은 2026-12-22 전환 전까지 각각 이 실행기를 지정했다. 한쪽 설정 변경은 다른 쪽에 전파되지 않는다. 다른 PC에 패키지만 설치하면 배포 기본값이 적용된다.

- 윈도우용 Codex는 `thread/start`, `thread/resume`, `thread/fork` 요청 시 작업 디렉터리 기준으로 `config/read`를 호출한다. 저장된 스레드를 사용할 때는 저장 모델 정보도 확인한다. 이 처리는 `add_chrome_to_thread`에 있다. 앱 서버가 재시작되면 라우터가 `turn/start`의 `thread not found` 뒤 스레드를 스스로 다시 연다. 1.11.90까지는 이 자동 재개가 `config` 없이 나가서, 사용자 등록 크롬은 인자 없이, 기본 `devez-chrome`은 빠진 채 열렸다. 버전 1.11.91부터는 이 경로도 같은 함수를 거친다. 조회가 실패하면 예전처럼 크롬 설정 없이 재개한다. [요청 처리](../src/app_server.rs#L1338), [자동 재개](../src/app_server.rs#L1404)
- 함수 `add_chrome_mcp`는 기존 서버 이름에 `chrome`이 있거나 서버 설정에 `chrome-devtools-mcp`가 있으면 기본 서버를 추가하지 않는다. 명시적 비활성화와 요청별 크롬 설정도 존중한다. 1.11.89까지는 이 경우 사용자 등록을 그대로 썼다. 그래서 1.11.87의 표시 관련 인자가 적용되지 않았고, 크롬이 `--enable-automation`으로 떴다. 1.11.90에서는 켜져 있고 `command`나 `args`에 `chrome-devtools-mcp`가 있는 등록에 빠진 인자만 스레드 설정 `mcp_servers.<이름>.args`로 붙인다. `env` 같은 다른 값에만 그 문자열이 있는 등록은 대상이 아니다. `args`가 배열이 아닌 잘못된 등록은 바꾸지 않는다. `@0.` 버전 고정도 건너뛴다. 0.12.0 이하에는 `--ignoreDefaultChromeArg`가 없고 0.13.0부터 있다. 검토자가 실행해 보니 0.12.1은 이 인자를 무시했다. 그보다 오래된 버전은 확인하지 않아 0.x 전체를 그대로 둔다. 영문, 숫자, `-`, `_` 밖의 문자가 든 이름도 건너뛴다. Codex는 따옴표로 감싼 `"chrome.dev"` 같은 이름도 받아들이는데, 점이 있으면 점 경로 키가 다른 위치를 가리키기 때문이다. 이 함수는 Windows에서만 호출된다. 인자를 붙였으면 `true`를 돌려준다. 그래서 재개할 때 저장된 모델과 추론 강도를 보존하는 처리도 기본 서버 주입 때와 같게 탄다. [기본 서버 주입](../src/app_server.rs#L753), [인자 목록](../src/app_server.rs#L689)
- 프로젝트의 Claude 브리지에서 `makeOptions`는 사용자, 프로젝트, 로컬 설정을 읽는다. 이 PC의 `chrome-devtools` 등록은 사용자 설정에 있다. 당시 1.11.90의 Windows에서는 `unmarkedChromeServers`가 Claude 설정 파일(`CLAUDE_CONFIG_DIR` 또는 홈의 `.claude.json`)에서 사용자 범위와 로컬 범위 등록을 읽는다. 그중 `command`나 `args`에 `chrome-devtools-mcp`가 있는 stdio 등록에 인자를 붙여 같은 이름의 SDK 서버로 넘긴다. 설정 파일이 없지 않은데 읽지 못하면 표시 인자 없이 사용자 등록으로 시작한다. 이때 브리지 표준 오류에 `Chrome MCP arguments skipped`를 남긴다. 로컬 범위의 키는 `claudeProjectKey`가 Claude Code와 같게 계산한다. 하위 폴더에서는 git 루트를, 연결된 워크트리에서는 `.git` 파일의 `gitdir`와 `commondir`를 따라간 원본 저장소 루트를 쓴다. 작업 폴더와 상위 폴더 `.mcp.json`에 있는 이름과 `@0.` 고정은 건너뛴다. `.mcp.json` 이름을 건너뛰는 이유는 그 서버의 승인 절차를 Claude Code에 맡기기 위해서다. 프로젝트에서 끈 이름(`disabledMcpServers`)은 같은 이름의 SDK 서버에도 Claude Code가 적용하므로 따로 거르지 않는다. Windows가 아닌 환경에서는 사용자가 설치한 Claude Code를 버전과 관계없이 쓴다. 그래서 2.1.326보다 오래된 CLI가 `mcpServers`를 받고 시작에 실패하지 않도록 이 경로를 적용하지 않는다. [키 계산](../npm/bridge/claude-agent-sdk-bridge.mjs#L828), [브리지 설정](../npm/bridge/claude-agent-sdk-bridge.mjs#L887), [적용 위치](../npm/bridge/claude-agent-sdk-bridge.mjs#L1023)
- SDK에 넘긴 같은 이름 서버는 사용자 등록을 대체한다. 2026-12-19 SDK 0.3.353(Claude Code 2.1.353)에서 서버가 하나만 연결됐고, 범위는 `dynamic`이었다. 그래서 Devez Vibe MCP 상세 화면의 출처가 `User settings` 대신 `Set at runtime`으로 보인다. Codex의 스레드 설정 덮어쓰기는 실제 0.179.0에서 `command`를 유지한 채 `args`만 바꿨다. `config/mcpServer/reload` 뒤에도 같은 프로세스가 인자를 유지했다.
- 1.11.90까지의 기본 브라우저 지침은 일반 임시 프로필을 전제로 했다. 최초 주소는 시작 탭에 `navigate_page`로 열고, 별도 쿠키 공간이 필요할 때만 `isolatedContext`를 썼다. 버전 1.11.91부터는 공유 크롬 창 절의 지침을 따른다. [Codex 지침](../src/main.rs#L5958), [Claude 지침](../src/main.rs#L5992)

## 원본과 복사본의 수명

| 시점 | 실행기 동작과 확인할 점 |
|---|---|
| 원본 로그인 | 실행기의 `--login` 경로에서 일반 크롬이 전용 `master`를 연다. 원본이 비어 있으면 직접 로그인해서 초기화한다. |
| 서버 시작 | 이 PC의 실행기는 서버마다 `%TEMP%\devez_chrome_session-XXXXXX`에 임시 폴더를 만들고 `devez-owner`에 실행기 프로세스 번호를 기록한다. 프로필을 복사하고 그 경로를 `--userDataDir`로 전달한다. 크롬을 열기 전에는 `lockfile`이 없어도 실행기가 복사본을 사용 중이다. |
| 복사 범위 | 원본이 열려 있으면 마지막으로 원본을 닫을 때 만든 `snapshot`을 우선 사용한다. 그 외에는 `master`에서 복사한다. 캐시, 잠금, 이전 탭 세션, 확장 프로그램, 일부 통계 및 사전 파일은 제외한다. 파일 복사 실패 시 `devez-chrome: skipped`를 남기고 계속하므로 성공 여부는 계정 홈에서 확인한다. |
| 작업 중 | 두 창은 서로 다른 디렉터리를 사용한다. 복사본을 직접 지정하므로 이 경로에는 `--isolated`를 함께 넣지 않는다. 새로 연 창의 변경 사항을 원본에 병합하는 단계는 없다. |
| 정상 종료 | 실행기가 자식 서버의 종료 또는 실행 오류를 받으면 해당 복사본 삭제를 시도한다. 창을 닫은 시점과 서버가 종료된 시점은 다를 수 있다. |
| 1.11.88부터 Devez Vibe가 백엔드를 닫을 때 | `%LOCALAPPDATA%\devez-chrome\launch.mjs`가 있는 PC에서만 동작하고, 실행기와 같게 `TEMP` 환경 변수를 먼저 쓴다. 실행기가 이미 종료됐거나 지금 닫는 작업 개체에 속한 복사본을 찾는다. 작업 개체를 닫은 뒤 실행기 종료와 크롬 잠금 해제를 확인하고 소유 번호를 다시 대조한 다음, `devez-owner`를 맨 마지막에 지운다. 잠금 해제는 이 작업 개체의 복사본만 25ms 간격으로 함께 최대 750ms 기다린다. TEMP 나열과 삭제 시간은 이 예산 밖이다. 잠겨 있거나 지워지지 않는 예전 고아 복사본은 기다리지 않고 실행기 정리에 맡긴다. [종료 처리](../src/child_process.rs#L26), [대상 판별](../src/child_process.rs#L148) |
| 실행기 강제 종료 후 남은 경우 | 이 PC의 실행기는 다음 시작 때 전용 경로에서 소유 프로세스가 끝나고 잠금이 없는 복사본을 수거한다. 상위 프로그램 자체를 강제 종료했거나, 독립 실행한 Codex가 실행기를 먼저 종료했거나, 잠금 해제가 늦거나 삭제가 중간에 막힌 경우에 해당한다. 삭제가 막혀도 `devez-owner`는 남으므로 이 수거 대상에서 빠지지 않는다. |

기존 기본 경로 `%TEMP%\puppeteer_dev_chrome_profile-*`는 Devez Vibe가 실행 후 첫 백엔드를 등록할 때 한 번 검사한다. 마지막 수정 후 600초 이상 지났고 잠금이 없는 폴더가 대상이다. 예전 실행기는 같은 접두사를 써서 크롬을 열기 전에 다른 실행의 정리 작업으로 복사본을 잃을 수 있었다. 전용 경로 전환은 새 실행기부터 적용된다. [기본 경로 정리](../src/child_process.rs#L235)

원본과 스냅샷, 세션 복사본에는 로그인 상태가 들어 있다. 문서나 저장소에 프로필 파일, 쿠키 값, 계정 식별자, 인증 화면 원문을 넣지 않는다.

## 증상별 진단

| 증상 | 확인 순서 |
|---|---|
| 로그인 화면에 `There was a problem with verification. Please reload and try again.`이 뜸 | 지금 떠 있는 MCP 크롬의 명령줄에 `enable-automation`이 있는지 본다(`Get-CimInstance Win32_Process`, `--type=`이 없는 `chrome.exe`). 있으면 그 크롬을 띄운 등록과 Devez Vibe 버전을 확인한다. 순정 CLI나 표시 인자 적용 전 버전에서 시작한 세션이면 같은 오류가 난다. 기본 프로필을 다른 세션이 쓰고 있으면 새 세션은 `browser is already running` 오류를 내므로, 기존 크롬 창부터 닫는다. |
| 로그인 버튼이 비활성화되고 사람 확인 오류가 반복됨 | 로그인 제출 전 단계인지 확인한다. 기존 창에서는 Turnstile `600010`이 반복됐다. 원본 창에서 사람이 직접 인증하고 새 MCP에서 계정 홈을 확인한다. |
| 원본에서는 로그인되지만 작업 창에 로그인 폼이 나옴 | 해당 제공자의 등록 이름, 실행기 경로, 원본 잠금과 복사 경고, 서버 시작 시점, 별도 쿠키 공간 사용 여부를 확인한다. |
| 두 번째 세션에서 `browser is already running` 발생 | 두 서버가 같은 사용자 데이터 디렉터리를 가리키는지 확인한다. 정상 복사 경로에서는 각 서버에 서로 다른 임시 경로가 전달된다. |
| 업데이트 뒤에도 안내 줄 또는 이전 동작이 보임 | 실행 중인 세션의 시작 시각과 사용자 설정 우선순위를 확인한다. 이 PC의 Codex 등록에는 표시 관련 인자 3개를 2026-12-18에 넣었으므로, 그 전에 시작한 Codex 세션은 다시 열어야 안내 줄이 사라진다. 로컬 Codex에서 이전 로그인을 이어 쓴 결과와 배포 기본값의 첫 로그인 결과는 별도로 판정한다. |
| 실행기 경로를 찾지 못하거나 서버가 뜨지 않음 | 두 등록의 첫 인자와 실제 파일, Node.js와 npx 설치를 확인한다. 사용자 등록이 남아 있으면 실행기 파일을 삭제해도 기본 서버가 자동으로 활성화되지 않는다. |
| 세션을 여러 개 쓰면 작업표시줄에 크롬 창이 계속 늘어남 | 두 제공자의 크롬 등록이 별도 실행기(`node launch.mjs`)나 자체 프로필인지 본다. 이런 등록은 공유 창으로 바뀌지 않아 세션마다 창을 띄운다. `npx`로 시작하고 프로필 옵션이 없는 등록으로 바꾼 뒤 세션을 다시 연다. 2026-12-22에 이 PC에서 이렇게 해결했다. |
| 크롬을 열면 작업 탭 옆에 about:blank 빈 탭이 남음 | 떠 있는 크롬 본 프로세스(`--type=`이 없는 `chrome.exe`)의 명령줄과 부모 프로세스를 본다. `--user-data-dir`가 `devez_chrome_session-*`이나 다른 사용자 경로이고 인자에 `about:blank`가 있으면 공유 창이 아니라 사용자 등록이 직접 띄운 크롬이다. 공유 창은 `%LOCALAPPDATA%\DevezVibe\chrome-profile`과 `--no-startup-window`로 뜬다. 1.11.91과 1.11.92는 이런 세션에도 첫 호출부터 `new_page`를 쓰게 해 빈 탭이 남았다. 공유 창이 아닌 크롬 규칙이 들어간 버전에서도 세션을 새로 열어야 적용된다. 공유 창으로 옮기려면 해당 사용자 등록을 지우거나, `npx -y chrome-devtools-mcp@latest`처럼 `npx`나 `chrome-devtools-mcp`를 직접 실행하고 프로필 옵션을 주지 않는 형태로 바꾼다. |
| 종료 뒤 임시 폴더가 남음 | 먼저 접두사를 확인한다. 전용 복사본은 `devez-owner` 프로세스, 크롬 잠금과 다음 실행기 시작 시점을 확인한다. 기본 임시 프로필은 마지막 수정 시각과 이후 Devez Vibe 재실행 시점을 확인한다. |

공식 문서에서 Cloudflare는 `600*`을 봇 행동이 감지된 일반 확인 실패로 분류한다. 특정 크롬 인자 하나가 오류의 유일한 원인인지는 확인하지 못했다. 자동화 브라우저의 운영 환경 인증은 공식 지원 범위에서 제외된다. [오류 코드](https://developers.cloudflare.com/turnstile/troubleshooting/client-side-errors/error-codes/), [브라우저 지원 범위](https://developers.cloudflare.com/cloudflare-challenges/reference/supported-browsers/)

데스크톱용 ChatGPT의 내장 브라우저는 자체 로그인 상태를 관리한다. 이 PC에서 사용자가 보고한 내장 브라우저 로그인 성공의 세부 판정 원인은 미확인이다. [공식 안내](https://help.openai.com/en/articles/20001277-using-the-built-in-browser-in-the-chatgpt-desktop-app)

## 재확인 방법

아래 명령은 설치 버전, 실행기 존재 여부, 원본 잠금과 복사 규칙을 확인한다. 자체 검사는 가짜 파일을 생성해 복사 및 제외 항목을 검사한다. 실제 로그인 유지 여부는 새 세션에서 확인한다.

```powershell
dvz version
Test-Path -LiteralPath "$env:LOCALAPPDATA\devez-chrome\launch.mjs"
Test-Path -LiteralPath "$env:LOCALAPPDATA\devez-chrome\master\lockfile"
node "$env:LOCALAPPDATA\devez-chrome\launch.mjs" --self-test
```

두 제공자의 등록은 각각 `claude mcp get chrome-devtools`와 `codex mcp get devez-chrome`에서 명령과 첫 인자만 대조한다. 전체 사용자 설정 파일에는 다른 연결의 인증 정보도 들어갈 수 있다.

- 로그인 유지 검사는 새 서버의 `list_pages`로 시작 탭을 찾고 `navigate_page`로 `https://dash.cloudflare.com/`에 접속한 뒤 `take_snapshot`으로 계정 홈과 메뉴를 확인한다. 결과에는 로그인 화면 여부와 계정 메뉴 확인 여부만 남긴다.
- 동시 실행 검사는 두 서버를 동시에 열어 복사 경로가 서로 다른지, 각각 계정 홈이 열리는지, 한 서버를 종료해도 다른 창이 유지되는지 확인한다. 종료한 복사본의 정리 여부도 별도로 기록한다.
- 기본 설정 회귀는 `chrome_mcp_preserves_user_servers_and_thread_options`와 `only_orphaned_browser_profiles_are_removed`에서 검사한다. 전용 경로는 `chrome_session_cleanup_protects_idle_and_locked_profiles`에서 이미 끝난 실행기의 복사본을 지우는지, 정확히 어떤 복사본을 후보로 잡는지, 다른 실행기, 잠금, 잘못된 소유 번호, 유사 경로, 정션을 보호하는지, 삭제가 막혀도 `devez-owner`가 남는지 검사한다. 공유 창이 아닌 크롬의 탭 규칙은 `separate_chrome_servers_get_the_blank_tab_rule`, `a_new_codex_thread_gets_the_blank_tab_rule_from_its_settings`, 브리지 `--self-test`가 검사한다. 실제 모델 턴은 기본 제외 시험 `live_codex_separate_chrome_leaves_no_blank_tab`과 `live_claude_separate_chrome_leaves_no_blank_tab`을 `cargo test --bin dvz -- --ignored --exact app_server::tests::<이름> --nocapture`로 하나씩 돌린다. Claude 시험의 모델은 환경 변수 `DEVEZ_TEST_CLAUDE_MODEL`로 바꾸며 기본은 `claude:sonnet`이다. 둘 다 이 PC의 사용자 설정에 공유 창이 아닌 크롬 등록이 있어야 한다. 2026-12-22 전환 뒤에는 그런 등록이 없어 Codex 시험은 모델 호출 전에 전제 검사에서 멈춘다. Claude 시험에는 이 검사가 없으므로 등록을 되돌린 뒤에만 돌린다. 첫 턴 뒤 시험 프로세스의 자손인 크롬 창만 닫고 다른 주소를 다시 연 다음, 마지막 `list_pages`에 그 작업 탭 하나만 남는지 본다. 실제 크롬 창이 열렸다 닫히므로 시험 중에는 창을 건드리지 않는다. [서버 검사](../src/app_server.rs#L2310), [탭 규칙 검사](../src/app_server.rs#L2418), [Codex 실제 턴 검사](../src/app_server.rs#L2770), [Claude 실제 턴 검사](../src/app_server.rs#L2851), [전용 경로 검사](../src/child_process.rs#L359), [기본 경로 검사](../src/child_process.rs#L440)
- 배포 기본값으로 복귀할 때는 이 PC에서 추가한 Codex 사용자 `[mcp_servers.devez-chrome]` 항목을 설정에서 제거하고 새 세션의 유효 설정을 확인한다. `enabled = false`로 등록을 남기면 기본 주입도 중지된다. 두 제공자가 같은 원본을 참조하므로 한쪽 등록을 바꾸면서 원본을 삭제하지 않는다.

## 검증 기록 (2026-12-18)

세션 번호는 이 PC의 로컬 대화 기록을 가리키는 앞 8자리다.

| 근거 | 확인한 결과 | 검증 한계 |
|---|---|---|
| 초기 Codex 세션 `01a287ea` 및 후속 세션 | 자동화 상태인 작업 창에서 확인 오류와 비활성 로그인 버튼을 확인했다. 후속 세션에서 `600010` 반복도 관찰했다. | 계정 비밀번호를 제출하기 전 단계였다. |
| Claude 세션 `59e5ea5c` | 사용자 직접 로그인과 2단계 인증 성공을 기록했다. 원본을 만든 뒤 같은 실행 명령으로 두 복사본을 동시에 열어 각각 한 탭에서 계정 홈 진입과 종료 후 정리를 확인했다. | 동일한 실행 명령으로 진행한 시험이다. 두 제공자를 섞은 동시 실행은 별도 검증이 필요하다. |
| 후속 Codex 세션 `01a287ec` | 실제 Codex CLI 0.179.0의 새 `app-server`에서 사용자 설정과 임시 복사본 한 개를 확인했다. 추가 로그인 없이 계정 경로와 계정 홈, 도메인, Workers 메뉴가 보였다. | 기존 로그인 유지 시험이다. 종료 직후 복사본 하나가 남았고 수동 삭제는 자동 검토에서 차단됐다. 이후 재확인 시 해당 경로는 사라졌다. 삭제 주체는 미확인이다. |
| 배포 기본값 1.11.87 | 배포 기록상 1.12.0 실행 인자를 사용한 시험에서 자동화 안내 줄이 사라지고 `navigator.webdriver`가 `false`였다. [배포 이력](배포-버전-갱신.md) | 배포 기본값만 적용한 실제 Codex 세션에서 신규 로그인은 미검증이다. |
| 문서 작성 시 재확인 | 설치 버전 1.11.87, 사용자 범위 Claude 연결 성공, Codex 등록 활성화, 두 등록의 동일 실행기 경로, 로컬 인자 차이, 원본 복사 규칙과 자체 검사 통과를 확인했다. | 실행기와 원본은 이 PC의 로컬 파일이다. `@latest`로 지정한 패키지의 실제 버전은 달라질 수 있다. |
| 유휴 상태 회귀 | 잠금이 없는 복사본의 수정 시각을 620초 전으로 설정해 기본 정리 코드를 실행했다. 이전 경로에서는 양쪽 복사본이 사라지고 로그인 화면이 떴다. 전용 경로에서는 양쪽 모두 복사본을 유지하고 계정 홈까지 열렸다. | 대기 시간은 수정 시각으로 모사했다. |
| 종료 및 교차 사용 회귀 | 수정한 작업 개체 코드를 시험 호스트로 컴파일했다. 같은 임시 폴더에서 실제 Codex 앱 서버와 Claude 등록 명령으로 실행한 크롬 MCP를 함께 열었다. 정상 종료는 Codex부터, 작업 개체 강제 종료는 Claude부터 진행했다. 두 시험 모두 복사본이 2개에서 1개, 0개로 줄었고 상대 창의 로그인과 로컬 한글 입력, 저장, 탭 조작을 확인했다. | 출시 전 코드의 시험 결과다. 이 정리는 1.11.88부터 들어가고, 1.11.87에는 없다. |
| 출시 전 검수 보강 | 코드, 실행, 문서 검수를 따로 받은 뒤 다음을 고쳤다. 삭제할 때 `devez-owner`를 맨 마지막에 지운다. 이 작업 개체의 복사본만 기다린다. 로컬 실행기가 있는 PC에서만 TEMP를 읽고, `TEMP` 환경 변수를 먼저 쓴다. 단위 시험에 이미 끝난 실행기, 잠긴 고아, 정션, 삭제 차단, 정확한 후보 목록을 더했고 12회 반복 통과했다. | 실제 크롬을 띄운 세션 종료 시험은 출시 뒤 설치본으로 확인해야 한다. |
| 독립 실행 복구 | 독립 Codex 앱 서버 종료 후 남은 복사본 한 개가 같은 임시 폴더를 쓰는 다음 Claude 실행기 시작 때 정리됐다. | 독립 실행에서는 다음 실행기 시작 전까지 남을 수 있다. |

## 검증 기록 (2026-12-19, 사용자 등록에 표시 인자 고정)

| 근거 | 확인한 결과 | 검증 한계 |
|---|---|---|
| 증상 재현 | 사용자 보고와 같은 오류였다. 떠 있던 MCP 크롬은 Devez Vibe의 Claude 세션이 사용자 등록(`npx -y chrome-devtools-mcp@latest`)으로 띄운 것이었다. 명령줄에 `--enable-automation`이 있었고 기본 프로필 `~/.cache/chrome-devtools-mcp/chrome-profile`을 썼다. Codex도 같은 이름의 사용자 등록이 있어 기본 `devez-chrome`이 주입되지 않았다. | 실행기 폴더와 로컬 인자가 사라진 시점은 미확인이다. |
| Cloudflare 비교 | `chrome-devtools-mcp` 1.17.0을 `--isolated`로 띄워 `https://dash.cloudflare.com/login`을 열고 25초 뒤 화면을 읽었다. 인자가 없으면 확인 오류 문구가 떴다. 인자 3개를 넣으면 `navigator.webdriver`가 `false`였고, 크롬 명령줄에 `enable-automation`이 없었으며, 확인 오류 없이 이메일, 비밀번호 칸과 `Sign in` 버튼이 보였다. | 계정 정보를 넣고 로그인을 제출하는 단계는 시험하지 않았다. 제출 때 추가 확인이 뜨는지는 미확인이다. |
| Codex 실제 경로 | 실제 Codex 0.179.0 `app-server`의 `config/read`는 이 PC 등록을 `command`, `args`, `enabled`로 돌려줬다. 스레드 시작 요청에 `mcp_servers.chrome-devtools.args`를 넣자 `npx -y chrome-devtools-mcp@latest`에 인자 3개가 붙은 서버 하나만 떴다. 넣지 않으면 인자 없이 떴다. | `dvz` 전체를 띄운 Codex 세션 시험은 하지 않았다. `config/read` 응답, `add_chrome_mcp` 단위 시험, 실제 덮어쓰기를 각각 확인했다. |
| Claude 실제 경로 | 수정한 브리지로 실제 사용자 설정에서 `session/start`만 보냈다(모델 호출 없음). MCP 상태는 `chrome-devtools` 하나, 연결됨, 출처 `dynamic`이었다. 실행된 `npx` 인자에 3개가 붙어 있었다. 같은 SDK에서 덮어쓰기 없이 열면 인자 없이 떴다. | 플러그인이 제공하는 `chrome-devtools-mcp`는 대상이 아니다. |
| 자동 검사 | Rust 전체 1,794개 통과(38개 기본 제외), 브리지 `--self-test` 통과. `chrome_mcp_preserves_user_servers_and_thread_options`에 사용자 등록 인자 추가, 직접 설치 명령, 꺼진 등록, `@0.12.0` 고정, 실행기 등록, URL 서버, 이미 붙은 등록을 넣었다. 브리지 `runChromeArgsSelfTest`에는 워크트리의 원본 저장소 루트 키, 작업 폴더 키 무시, 상위 `.mcp.json` 이름, `env`에만 문자열이 있는 등록, 배열이 아닌 `args`, 설정 파일 없음을 넣었다. 끈 이름은 Claude Code 동작이라 자체 검사로는 확인할 수 없어, SDK를 올릴 때 실측한다. | 구버전 패키지의 거부 동작은 0.6.0~0.20.0 패키지에서 옵션 유무만 확인했고 실행하지 않았다. |
| 검수 보강 실측 | 임시 `CLAUDE_CONFIG_DIR`와 git 저장소로 실제 Claude Code 2.1.353을 확인했다. 하위 폴더에서는 git 루트 키의 로컬 등록만 읽었다. 워크트리 하위 폴더에서는 원본 저장소 루트 키만 읽었고, 작업 폴더 키와 워크트리 루트 키는 무시했다. 이 근거로 처음 구현의 작업 폴더 키 조회를 고쳤다. 고친 브리지를 같은 구성으로 띄우자 사용자, 로컬 크롬 등록은 `dynamic`이 됐고, 작업 폴더 키 항목은 나타나지 않았으며, 다른 사용자 등록과 `devez-computer`는 그대로였다. Codex는 `"chrome.dev"` 같은 이름을 `config/read`에서 그대로 돌려줘서 이름 검사를 더했다. | 서브모듈 안에서 Claude Code가 쓰는 키는 확인하지 않았다. 브리지는 서브모듈 루트를 쓴다. |
| 독립 검토 | 읽기 전용 검토자는 심각 0건, 보통 0건, 경미 6건으로 통합 가능하다고 판정했다. 검토자는 `reconnectMcpServer`가 정상 동작함을 직접 확인했다. 대체된 서버를 `toggleMcpServer(false)`로 끄면 `disabledMcpServers`에 기록되는 것도 확인했다. 경미 사항 중 네 가지를 반영했다. 구버전 주석을 사실대로 고쳤고, 대상 판별을 `command`·`args`로 좁혔고, 배열이 아닌 `args`를 건너뛰게 했고, 읽기 실패를 기록하게 했다. 끈 이름 보존은 SDK 문서의 상향 점검 항목으로 남겼다. 시작 때 꺼진 서버를 세션 중에 켜면 인자가 빠진다는 추정은 맞지 않다. 현재 코드는 꺼진 이름도 `dynamic`으로 넘기고, 실측에서 꺼진 상태로 등록됐다. | `dvz` 전체로 띄운 Codex 재개·분기 실세션, 모델 호출이 있는 Claude 턴, Windows가 아닌 환경은 시험하지 않았다. |

## 다른 경로 점검 (2026-12-19, 1.11.90 배포 뒤)

| 경로 | 결과 |
|---|---|
| Codex 앱 서버 재시작 뒤 자동 재개 | 크롬 설정이 빠지는 결함이 있어 고쳤다(1.11.91). `an_unloaded_codex_turn_resumes_once_before_retrying`가 재개 요청에 인자와 저장 모델, 추론 강도가 실리는지, `a_failed_chrome_lookup_still_resumes_an_unloaded_codex_turn`가 조회 실패에도 재개되는지 검사한다. |
| Codex 요청 `config` | 호스트는 `model_reasoning_effort`, `model_verbosity`만 넣는다. 크롬 문자열 때문에 주입을 건너뛰는 경로는 없다. 관리자 권한의 `cua_repl` 복제는 앱 서버 실행 인자(`-c`)라 해당하지 않는다. |
| Claude 다른 `query` | 제목 생성 같은 경로는 `settingSources: []`라 사용자 MCP를 읽지 않는다. 스킬 목록 조회는 설정을 읽지만 `tools: []`라 크롬을 띄우지 않는다. 하위 에이전트는 부모의 대체된 서버를 이름으로 쓴다. |
| Claude 플러그인, 관리 설정, 에이전트 파일 | 이 PC에는 크롬, Playwright, Puppeteer MCP를 담은 플러그인이 없다. `managed-mcp.json`과 사용자 에이전트 파일의 MCP 정의도 없다. 생기면 대상이 아니다. |
| OpenCode | Devez Vibe는 `session/new`에 MCP를 넣지 않는다. 이 PC의 OpenCode 설정에는 크롬 MCP가 없고 `@playwright/mcp`가 있다. |
| Playwright MCP | 최신 `@playwright/mcp@latest`(0.0.87)는 `--disable-blink-features=AutomationControlled`를 스스로 붙인다. 실측에서 크롬 명령줄에 `--enable-automation`이 없었고, `navigator.webdriver`는 `false`였으며, Cloudflare 로그인 화면에 확인 오류가 없었다. Claude의 TalkRemind 로컬 등록도 `@latest`다. 구버전 고정은 확인하지 않았다. |
| `rea` | `rea-agents`는 자체 Playwright 1.58.2로 크롬을 띄우며, 이 버전은 `--enable-automation`을 붙인다. 웹 분석용 시나리오 브라우저이고 Devez Vibe가 관리하는 경로가 아니어서 손대지 않았다. |
| 남은 예외 | 비 Windows, `@0.x` 고정, `.mcp.json`의 같은 이름, 플러그인이 제공하는 크롬 MCP는 1.11.90에서도 인자 없이 뜬다. |

## 검증 기록 (2026-12-21, 공유 창이 아닌 크롬의 빈 탭)

| 근거 | 결과 | 한계 |
|---|---|---|
| 증상 재현 | 사용자 화면에 about:blank 탭과 Cloudflare 계정 홈 탭이 함께 보였다. 그 크롬은 Claude 사용자 등록 `chrome-devtools`(`node launch.mjs npx -y chrome-devtools-mcp@latest`)가 띄웠고, 명령줄에 `--user-data-dir=...\devez_chrome_session-*`, `--remote-debugging-pipe`, `about:blank`가 있었으며 `--no-startup-window`는 없었다. Codex 등록 `devez-chrome`도 같은 실행기(`chrome-devtools-mcp@1.12.0`)였고 공유 프로필 폴더는 만들어진 적이 없었다. 설치본 1.11.92 브리지의 `chromeOptions`는 `node` 실행 명령을 판별하지 않아 공유 창으로 바꾸지 않는다. | |
| 자동 검사 | `separate_chrome_servers_get_the_blank_tab_rule`이 공유 창 추가와 합류, 실행기 등록, 규칙만 더할 때 설정 변경 없음, 줄바꿈과 백틱이 든 이름, 꺼진 등록, 모델 기록이 없는 저장 스레드, 공유 서버가 없는 대체 경로, 요청별 크롬 설정, 브라우저 규칙이 없는 지침과 지침이 없는 요청, Claude 지침의 삽입 위치와 끝의 한국어 규칙을 검사한다. 브리지 자체 검사는 `separate` 목록, 걸러지는 이름, 삽입 위치, `$&`가 든 이름, 끝의 한국어 규칙과 `makeOptions`가 받은 문구를 시스템 지침에 붙이는지 검사한다. `a_new_codex_thread_gets_the_blank_tab_rule_from_its_settings`는 새 Codex 스레드 요청이 설정 조회 뒤 규칙을 받는지 본다. 최종 변경 뒤 Rust 기본 1,827개가 통과했고 41개는 기본 제외였으며, 브리지 자체 검사도 통과했다. | |
| 1차 독립 검토 | 판정 "수정 필요". 보통 1건(서버 이름 주입)과 경미 4건(규칙 문구 범위, 꺼진 서버 이름, 분기와 자동 재개의 지침 상속, 시험 빈틈)이었다. 보통은 서버 이름이 검증 없이 시스템 지침에 들어가 `.mcp.json`이 지시문을 끼워 넣을 수 있다는 지적으로, 이름 규칙을 양쪽에 넣었다. 경미 중 문구를 좁히고, 꺼진 Codex 등록을 빼고, 시험을 보강했다. 시험 빈틈 가운데 "Claude 실제 시험에 공유 서버가 없다"는 지적은 시험 프로세스도 `mcp_server()`로 `DEVEZ_CHROME_MCP`를 넘기므로 사실과 달라 재검토에서 철회됐다. 재검토 판정은 "통합 가능"이었다. | 분기와 자동 재개의 지침 상속, Claude가 끈 서버나 승인 전 서버의 이름, 이름이 걸러진 서버만 있을 때의 빈 탭은 한계로 남겼다. |
| 배포 전 검수 | 코드, 실행, 문서 검수를 따로 받았다. 코드 검수는 "배포 가능"으로 심각과 보통이 없었다. 경미 4건은 Claude가 끈 서버와 승인 전 서버 이름을 넣는 점, Codex 분기의 규칙 미갱신, 세션 중 켠 Codex 별도 서버의 규칙 누락, 연결 경로를 기본 시험이 직접 확인하지 않는 점이었고, 마지막은 연결 경로 시험 두 개를 더해 반영했다. 문서 검수는 "수정 필요"(보통 1건, 경미 7건)였다. 이 기록이 2026-12-19 절 안에 끼어 그 절의 문단까지 이 날짜로 읽히던 것을 지금 위치로 옮기고 경미 사항을 고쳤다. 실행 검수에서는 첫 턴 다섯 번이 모두 규칙대로였지만, Codex 한 번은 두 턴 사이에 크롬이 다시 떠서 새 about:blank만 남았다. 세션 중에 창을 닫았다 다시 열 때도 같은 빈 탭이 생기므로 규칙을 `new_page`마다 확인하게 넓혔다. | 세션 중 켠 Codex 별도 서버, 플러그인이나 관리형 설정의 크롬 서버, 두 별도 서버를 함께 쓰는 세션은 시험하지 않았다. |
| 실제 Codex 턴 | `live_codex_separate_chrome_leaves_no_blank_tab`을 이 PC의 Codex 설정 그대로 돌렸다. 공유 창이 아닌 서버로 `devez-chrome`을 찾았고, 모델이 `list_pages` 뒤 1번 탭에 `navigate_page`로 열어 마지막 목록에 작업 탭 하나만 남았다. 문구를 좁힌 뒤에도 같았다. 지침의 브라우저 절 이름만 바꿔 규칙이 붙지 않게 한 대조 실행에서는 모델이 곧바로 `new_page`를 불러 `1: about:blank`가 남았다. 규칙을 `new_page`마다 확인하게 넓힌 뒤에는 첫 턴 뒤 시험이 띄운 크롬 창을 닫고 다른 주소를 다시 열게 했다. 모델은 `list_pages`로 다시 뜬 시작 탭을 확인하고 `navigate_page`로 열어, 마지막 목록에 다시 연 작업 탭 하나만 남았다. | Codex 기본 모델로 시험했다. 실행 검수의 두 번 중 한 번은 턴 사이 재시작으로 빈 탭만 남았고, 그 원인이 사용자 조작인지 다른 요인인지는 확인하지 못했다. 같은 등록을 쓰는 ChatGPT 데스크톱 앱의 Codex는 Devez Vibe 지침을 받지 않아 이 수정이 적용되지 않는다. |
| 실제 Claude 턴 | `live_claude_separate_chrome_leaves_no_blank_tab`을 이 PC의 Claude 설정 그대로 `claude:sonnet`으로 돌렸다. 규칙이 있으면 `list_pages` 뒤 1번 탭에 `navigate_page`로 열었고 마지막 목록은 작업 탭 하나였다. 문구를 좁힌 뒤에도 같았다. 같은 시험에서 규칙만 빼자 모델이 곧바로 `new_page`를 불러 `1: about:blank`가 남았다. 실행 검수에서 `claude:opus` 두 번도 첫 턴이 규칙대로였다. 규칙을 넓힌 뒤 창을 닫고 다시 여는 단계에서 sonnet은 `navigate_page`, `list_pages`, `navigate_page` 순서로, opus는 `list_pages`, `navigate_page` 순서로 열어 둘 다 다시 연 작업 탭 하나만 남았다. | 규칙 준수는 모델 판단에 달려 있다. 시험 뒤 실행기 복사본이 남은 경우가 있었고, 다음 실행기 시작 때 정리되거나 소유 프로세스 종료와 잠금 없음을 확인한 뒤 지웠다. |

## 검증 기록 (2026-12-22, 이 PC를 공유 창으로 전환)

| 근거 | 결과 | 한계 |
|---|---|---|
| 원인 | 사용자가 세션을 여러 개 쓰면 작업표시줄에 크롬이 계속 생긴다고 보고했다. Claude `chrome-devtools`와 Codex `devez-chrome`이 모두 `node launch.mjs`로 등록돼 있었고, 실행기와 프로필 복사본이 7개씩 떠 있었다. 공유 프로필 폴더는 만들어진 적이 없었다. 공유 창 판별은 `npx`나 `chrome-devtools-mcp`를 직접 실행하는 등록만 알아보므로, 이 등록은 세션마다 별도 창을 띄웠다. 제품 코드는 바꾸지 않았다. | |
| 전환 | 사용자가 공유 창과 기존 로그인 복사를 선택했다. 두 등록에서 `node`와 `launch.mjs` 경로만 빼고 `npx`로 시작하게 했다. 나머지 인자와 Codex 시간 제한은 그대로다. | 전환 전에 연 세션은 다시 열 때까지 별도 창을 쓴다. Devez Vibe 밖의 순정 Claude Code와 Codex는 `chrome-devtools-mcp` 기본 프로필로 뜨므로 한 번에 한 세션만 쓸 수 있다. |
| 로그인 복사 | 원본이 닫혀 있고 공유 프로필 폴더가 없을 때, `master`를 실행기의 제외 목록대로 `chrome-profile`에 한 번 복사했다. 만료되지 않은 원본 쿠키 70개가 모두 공유 프로필의 크롬에서 값이 풀렸다. | Cloudflare는 로그인 화면이 떴다. 기존 실행기로 열어도 같았으므로 복사 문제가 아니라 원본 로그인이 이미 만료된 상태였다. 다른 사이트의 로그인 상태는 확인하지 않았다. |
| 창 공유 | 설치본 1.11.99의 중계 두 개로 탭을 하나씩 열자 크롬 1개, 창 1개, 탭 2개였고 빈 탭은 없었다. 탭을 모두 닫자 약 10초 뒤 크롬과 디버깅 포트가 닫혔다. | |
| 새 세션 연결 | 바뀐 실제 설정으로 새 Claude 세션과 Codex 스레드를 열자 `chrome-devtools`와 `devez-chrome`이 각각 도구 32개로 연결됐고 `launch.mjs`는 뜨지 않았다. Codex 등록이 공유 창으로 판별되는 것은 `live_codex_separate_chrome_leaves_no_blank_tab`이 전제 검사에서 멈추는 것으로 확인했다. | 이 확인에서는 모델 턴을 돌리지 않았다. Codex 스레드의 덮어쓰기 값은 확인 스크립트가 직접 넣었다. |
| 예외 점검 | 실제 모델 턴에서 Claude와 Codex의 본 대화와 하위 에이전트가 모두 한 창을 썼다. 크롬이 꺼진 상태에서 연결 네 개가 동시에 첫 탭을 여는 시험도 3회 모두 창 1개였다. 두 연결이 동시에 입력, 클릭, 캡처를 해도 섞이지 않았다. Claude 프로젝트 106개와 Codex 후보 폴더 192개의 설정, 켜진 Claude 플러그인에는 다른 크롬이나 Playwright 등록이 없었다. 설정 파일을 계속 바꿔 쓰는 동안 4,780번 읽어도 실패가 없었다. 전환 뒤 사용자가 새로 연 세션도 모두 공유 창 중계를 썼다. | 모델 턴은 제공자마다 한두 번이다. |
| 찾은 예외와 차단 | `new_page`의 `isolatedContext`는 공유 창에서도 컨텍스트마다 창을 하나씩 더 띄웠다. 일반 탭 2개일 때 창 1개였고, 이 옵션을 두 번 쓰자 창 3개가 됐다. 최근 14일 Claude 기록에서 새 탭 177회 중 78회가 이 옵션을 썼고, 피하라는 지침이 적용된 2026-12-21 이후에는 22회 중 0회였다. 지침만으로는 보장할 수 없어 중계에서 막았다. 공유 창 연결이 내놓는 도구 32개 중 창을 만드는 것은 이것뿐이다. [회귀 시험](../scripts/test-chrome-tabs.mjs) | 배포해야 설치본에 적용된다. 로그인이 없는 깨끗한 상태로 여는 시험은 공유 창에서 할 수 없다. |
| 남은 예외 | 전환 전에 연 세션, 차단된 사이트를 읽을 때 자체 크롬을 잠깐 여는 `insane-search` 스킬, Devez Vibe 밖에서 실행한 Claude Code와 Codex(`luna-loop`가 부르는 `codex exec` 포함)는 별도 창을 쓴다. 최근 14일 Codex 기록에 `codex exec` 세션은 없었다. | 페이지가 스스로 여는 팝업 창과 사용자가 개인 크롬을 지정한 작업은 막지 않는다. |

되돌리려면 Claude `chrome-devtools`와 Codex `[mcp_servers.devez-chrome]`의 `command`를 `node`로, `args` 맨 앞을 `launch.mjs`의 전체 경로와 `npx`로 바꾼다. 실행기와 원본 폴더는 이를 위해 남겨 뒀다. 전환 전에 연 세션의 복사본 정리도 `launch.mjs`가 있어야 동작하므로 그 세션이 모두 끝나기 전에는 지우지 않는다.

Claude Code 세션 안에서는 `claude mcp add-json <이름> -`처럼 JSON을 표준 입력으로 넘기는 등록이 거부된다. `remove` 뒤에 이 오류가 나면 등록이 빠진 채 남으므로 JSON을 명령 인자로 넘긴다.
