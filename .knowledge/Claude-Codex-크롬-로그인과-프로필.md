# 크롬 작업 창 로그인과 프로필 관리 (Claude, Codex)

2026-12-19 재확인 결과 이 PC에는 아래의 전용 실행기 폴더(`%LOCALAPPDATA%\devez-chrome`)가 없었다. Claude와 Codex 모두 `chrome-devtools`라는 이름의 `npx -y chrome-devtools-mcp@latest` 등록을 인자 없이 사용했다. 누가 언제 바꿨는지는 확인하지 못했다. 원본·복사본 절은 실행기를 다시 설치했을 때를 위한 기록이다. 현재 동작은 [설정 우선순위와 버전 차이](#설정-우선순위와-버전-차이)를 본다.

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
| 이 PC의 Claude | 사용자 파일 `%USERPROFILE%\.claude.json`의 `mcpServers.chrome-devtools`. 2026-12-18 기록에서는 실행 명령이 `node`, 첫 인자가 아래 실행기였다. 2026-12-19에는 `npx -y chrome-devtools-mcp@latest`였다. | 원본 복사본을 쓴다. 패키지는 `chrome-devtools-mcp@latest`로 시험 당시 1.17.0이었다. 크롬 표시 관련 인자 3개가 있다. |
| 이 PC의 Codex | 사용자 파일 `%USERPROFILE%\.codex\config.toml`. 2026-12-18 기록에서는 `[mcp_servers.devez-chrome]`의 실행 명령이 `node`, 첫 인자가 같은 실행기였다. 2026-12-19에는 그 항목이 없었고 `[mcp_servers.chrome-devtools]`가 `npx -y chrome-devtools-mcp@latest`로 등록돼 있었다. | 원본 복사본을 쓴다. 패키지는 `chrome-devtools-mcp@1.12.0`으로 고정했다. 배포 기본값의 표시 관련 인자 3개는 2026-12-18에 이 로컬 설정에도 넣었다. |

공통 실행기는 `%LOCALAPPDATA%\devez-chrome\launch.mjs`이고 바로 옆의 `master`가 원본이다. 양쪽 설정은 각각 이 실행기를 지정한다. 한쪽 설정 변경은 다른 쪽에 전파되지 않는다. 다른 PC에 패키지만 설치하면 배포 기본값이 적용된다.

- 윈도우용 Codex는 `thread/start`, `thread/resume`, `thread/fork` 요청 시 작업 디렉터리 기준으로 `config/read`를 호출한다. 저장된 스레드를 사용할 때는 저장 모델 정보도 확인한다. [요청 처리](../src/app_server.rs#L360)
- 함수 `add_chrome_mcp`는 기존 서버 이름에 `chrome`이 있거나 서버 설정에 `chrome-devtools-mcp`가 있으면 기본 서버를 추가하지 않는다. 명시적 비활성화와 요청별 크롬 설정도 존중한다. 1.11.89까지는 이 경우 사용자 등록을 그대로 썼다. 그래서 1.11.87의 표시 관련 인자가 적용되지 않았고, 크롬이 `--enable-automation`으로 떴다. 1.11.90부터는 켜져 있고 `command`나 `args`에 `chrome-devtools-mcp`가 있는 등록에 빠진 인자만 스레드 설정 `mcp_servers.<이름>.args`로 붙인다. `env` 같은 다른 값에만 그 문자열이 있는 등록은 대상이 아니다. `args`가 배열이 아닌 잘못된 등록은 바꾸지 않는다. `@0.` 버전 고정도 건너뛴다. 0.12.0 이하에는 `--ignoreDefaultChromeArg`가 없고 0.13.0부터 있다. 검토자가 실행해 보니 0.12.1은 이 인자를 무시했다. 그보다 오래된 버전은 확인하지 않아 0.x 전체를 그대로 둔다. 영문, 숫자, `-`, `_` 밖의 문자가 든 이름도 건너뛴다. Codex는 따옴표로 감싼 `"chrome.dev"` 같은 이름도 받아들이는데, 점이 있으면 점 경로 키가 다른 위치를 가리키기 때문이다. 이 함수는 Windows에서만 호출된다. 인자를 붙였으면 `true`를 돌려준다. 그래서 재개할 때 저장된 모델과 추론 강도를 보존하는 처리도 기본 서버 주입 때와 같게 탄다. [기본 서버 주입](../src/app_server.rs#L686), [인자 목록](../src/app_server.rs#L683)
- 프로젝트의 Claude 브리지에서 `makeOptions`는 사용자, 프로젝트, 로컬 설정을 읽는다. 이 PC의 `chrome-devtools` 등록은 사용자 설정에 있다. 1.11.90부터 Windows에서는 `unmarkedChromeServers`가 Claude 설정 파일(`CLAUDE_CONFIG_DIR` 또는 홈의 `.claude.json`)에서 사용자 범위와 로컬 범위 등록을 읽는다. 그중 `command`나 `args`에 `chrome-devtools-mcp`가 있는 stdio 등록에 인자를 붙여 같은 이름의 SDK 서버로 넘긴다. 설정 파일이 없지 않은데 읽지 못하면 표시 인자 없이 사용자 등록으로 시작한다. 이때 브리지 표준 오류에 `Chrome MCP arguments skipped`를 남긴다. 로컬 범위의 키는 `claudeProjectKey`가 Claude Code와 같게 계산한다. 하위 폴더에서는 git 루트를, 연결된 워크트리에서는 `.git` 파일의 `gitdir`와 `commondir`를 따라간 원본 저장소 루트를 쓴다. 작업 폴더와 상위 폴더 `.mcp.json`에 있는 이름과 `@0.` 고정은 건너뛴다. `.mcp.json` 이름을 건너뛰는 이유는 그 서버의 승인 절차를 Claude Code에 맡기기 위해서다. 프로젝트에서 끈 이름(`disabledMcpServers`)은 같은 이름의 SDK 서버에도 Claude Code가 적용하므로 따로 거르지 않는다. Windows가 아닌 환경에서는 사용자가 설치한 Claude Code를 버전과 관계없이 쓴다. 그래서 2.1.326보다 오래된 CLI가 `mcpServers`를 받고 시작에 실패하지 않도록 이 경로를 적용하지 않는다. [키 계산](../npm/bridge/claude-agent-sdk-bridge.mjs#L828), [브리지 설정](../npm/bridge/claude-agent-sdk-bridge.mjs#L849), [적용 위치](../npm/bridge/claude-agent-sdk-bridge.mjs#L951)
- SDK에 넘긴 같은 이름 서버는 사용자 등록을 대체한다. 2026-12-19 SDK 0.3.353(Claude Code 2.1.353)에서 서버가 하나만 연결됐고, 범위는 `dynamic`이었다. 그래서 Devez Vibe MCP 상세 화면의 출처가 `User settings` 대신 `Set at runtime`으로 보인다. Codex의 스레드 설정 덮어쓰기는 실제 0.179.0에서 `command`를 유지한 채 `args`만 바꿨다. `config/mcpServer/reload` 뒤에도 같은 프로세스가 인자를 유지했다.
- 기본 브라우저 지침은 일반 임시 프로필을 전제로 한다. 로그인 여부를 판단할 때는 현재 실행기와 실제 페이지를 확인한다. 최초 주소는 시작 탭에 `navigate_page`로 열고 별도 쿠키 공간이 필요할 때만 `isolatedContext`를 쓴다. [Codex 지침](../src/main.rs#L5912), [Claude 지침](../src/main.rs#L5947)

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
- 기본 설정 회귀는 `chrome_mcp_preserves_user_servers_and_thread_options`와 `only_orphaned_browser_profiles_are_removed`에서 검사한다. 전용 경로는 `chrome_session_cleanup_protects_idle_and_locked_profiles`에서 이미 끝난 실행기의 복사본을 지우는지, 정확히 어떤 복사본을 후보로 잡는지, 다른 실행기, 잠금, 잘못된 소유 번호, 유사 경로, 정션을 보호하는지, 삭제가 막혀도 `devez-owner`가 남는지 검사한다. [서버 검사](../src/app_server.rs#L2076), [전용 경로 검사](../src/child_process.rs#L359), [기본 경로 검사](../src/child_process.rs#L440)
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
