# Windows 호스트 통합 주의사항

## 증상별 찾기

- 답하지 않은 비동기 질문이 완료로 표시됨: 아래 「Codex 비동기 질문의 호스트 대기 상태」.
- 한글 입력 뒤 영문이 덧붙음·누름 없이 놓기 이벤트만 옴: 「ConPTY 입력 변환」.
- 키 입력 검사는 통과하는데 실제로 친 글자에는 상태 초기화가 적용되지 않음: 「컴포저 글자 입력 경로」.
- `Ctrl+Backspace`가 공백·문장부호·줄바꿈을 함께 지움: 「Windows 단어 삭제 경계」.
- 재배선 뒤 상태줄이 빈 채로 남음: 「호스트 재배선 뒤 상태줄만 빈 채 남는 증상」.
- 복사한 글자는 정상인데 화면 한글이 깨짐·이모지 폭이 밀림: [글리프 진단](한글-글리프-깨짐-진단.md).
- 검색식 때문에 파일이 비워짐·배치 안 PowerShell이 오실행됨: 「cmd.exe 검색 명령」과 「배치 파일 안의 PowerShell 본문」.
- 재개한 세션이 마지막에 쓴 모델이 아니라 방을 만들 때 고른 모델로 열림: 「DevezCode 재개 인자와 기억된 모델」.
- 데스크톱에서는 Computer Use가 되지만 Vibe에서는 `native pipe` 연결이 실패함: 「Computer Use의 데스크톱 연결 수명」.
- 순정 Codex CLI에서는 커서 추적이 되지만 Vibe에서는 다름: 「순정 CLI와 실행 경로 비교」.
- 관리자 권한에서만 Codex가 `batch file arguments are invalid`로 시작 실패·시작 직후 연결 종료: 「배치 실행기의 인자 한계」.
- `dvz update`가 스킬 설치 중 `EPERM`으로 실패: 「스킬 폴더 링크」.
- Claude Computer Use가 터미널에 입력함·사용자 화면 노출 없이 검증해야 함: 「Claude Computer Use(`devez-computer`)」.
- dvz 화면 동작을 사용자 창 없이 시험해야 함·디버그 빌드가 시작 직후 스택 넘침으로 죽음: 「ConPTY로 실제 화면 시험」.
- DevezCode에서 dvz 세션을 삭제할 때 화면이 잠시 멈춤: 「DevezCode 세션 삭제 시 화면 멈춤」.

아래 배포·미배포 표현은 당시 기록이다. 비동기 질문 변경의 최종 배포는 같은 절의 Vibe 1.8.23·DevezCode 1.27.2 기록을 함께 읽는다. 현재 확인 위치는 [src/devezcode.rs](../src/devezcode.rs), [src/input_hub.rs](../src/input_hub.rs), [호스트 상태 검사](../scripts/test-devezcode-question-state.mjs)다.

## Computer Use의 데스크톱 연결 수명

- Windows Computer Use는 스킬 설치만으로 실행되지 않는다. [OpenAI 공식 문서](https://learn.chatgpt.com/docs/computer-use)는 데스크톱 앱을 실행 환경으로 설명한다. 앱 승인과 보안 정책은 별도로 유지한다.
- `config.toml`의 `mcp_servers.node_repl.env.SKY_CUA_NATIVE_PIPE_DIRECTORY`가 갱신되어도 이미 실행 중인 MCP 자식은 시작할 때 받은 환경을 유지하므로 현재 설정과 다른, 사라진 파이프로 연결할 수 있다. 주소 불일치만으로 데스크톱을 열거나 재시작한 동작이 직접 원인이라고 단정하지 않는다.
- 진단할 때 현재 설정, 실행 중인 `node_repl`의 해당 환경값, 실제 존재하는 파이프를 대조한다. 도구 목록에 나타나는 것과 실제 연결되는 것은 별개다. 설정 주소가 바뀌었다면 기존 MCP 재연결을 먼저 사용하며, 승인 우회나 헬퍼 직접 실행으로 대체하지 않는다.

### Computer Use 중단·커서 정리 경계

- Codex 0.163.0의 `turn/interrupt`는 정확한 `threadId`·`turnId`를 받는다. RPC 응답은 중단 완료가 아니며, `turn/completed`의 `interrupted` 상태까지 해당 턴을 추적한다. 일반 요청의 10분 제한과 달리 중단 요청은 5초 뒤 재시도할 수 있게 한다.
- Windows의 수동 Esc는 터미널 밖 포커스에서도 받을 수 있도록 별도 메시지 루프의 수동 입력 리스너로 전달한다. 첫 누름의 컴퓨터 조작 중단은 네이티브 헬퍼에 맡기고 모델 턴은 유지하며, 다음 새 누름에서만 `turn/interrupt`를 보낸다. 네이티브 중단 오류와 direct-helper marker도 컴퓨터 조작 중단으로만 기록한다. 첫 누름 이후에는 도구 호출이 끝나도 해당 턴의 다음 누름을 계속 감지한다.
- 전역 리스너가 받은 Esc의 터미널 전달과 반복 입력은 `src/input_hub.rs`에서 걸러 동일한 누름을 두 번 처리하지 않는다. 놓기 이후 늦게 도착한 터미널 입력도 보호하고, 전역 감지가 꺼진 상태에서 새로 누른 Esc는 일반 입력으로 처리한다. OS 입력을 소비하거나 다른 키를 기록하지 않으며, 주입된 Esc·키 반복·이미 끝난 턴의 신호는 새 작업을 중단시키지 않는다. 여러 턴이 겹치면 키를 누를 때 이미 Computer Use를 시작했던 턴만 처리한다.
- `cua_repl`은 도구 식별자로 인식한다. 구형 `node_repl`의 일반 JavaScript는 명시적인 `sky`/`cua` 호출이나 모듈 사용만 식별하므로, 이전 턴에 만든 임의 별칭만 쓰는 코드는 전역 Esc 활성화를 놓칠 수 있다. 모든 JS 호출을 Computer Use로 취급하지 않는다. 이 경우 네이티브 중단 결과·direct-helper marker 경로는 별도로 반영하지만, 네이티브 파이프가 marker를 반드시 만든다고 가정하지 않는다.
- SDK `@oai/sky` 0.7.11의 direct-helper 중단 marker는 `session_id`와 `turn_id`로 묶인다. 하위 에이전트의 `threadId`를 세션 경로로 대신 쓰지 않고 app-server의 `Thread.sessionId`를 따른다. marker는 읽기만 하며 삭제하여 SDK의 중단 경계를 해제하지 않는다.
- [Codex 0.163.0의 legacy notify](https://github.com/openai/codex/blob/rust-v0.163.0/codex-rs/core/src/session/turn.rs)는 정상 Stop 경로에만 있어 실패·중단 정리를 보장하지 않는다. 호환 처리는 Codex-home 설정에 이미 있는 정확한 `[절대 경로의 codex-computer-use.exe, "turn-ended"]` 형식만 자체 Computer Use 턴의 실패·중단·연결 종료에 재사용한다. 일반 알림 명령이나 셸 래퍼는 실행하지 않고, 새 CU가 시작됐으면 늦은 알림을 건너뛴다. plugin hook 신뢰 설정은 변경하지 않는다. notifier 종료 코드 성공은 실제 커서 복원의 증거가 아니다.
- 커서 복원은 공유 시스템 커서가 실제 투명한지 검사한 뒤 현재 커서 설정을 다시 읽는다. 정상 커서가 보인 첫 순간이나 600ms만으로 끝내지 않고 지연된 해제를 관찰한다. 활성 헬퍼가 보이면 다른 세션을 건드리지 않으며 `ShowCursor` 카운터, 사설 커서, 다른 프로세스의 창 위치는 변경하지 않는다. 새 CU·종료 경계는 복원 probe와 같은 gate로 보호한다.
- 파란 오버레이는 외부 OpenAI 네이티브 헬퍼 소유다. 공개된 물리 마우스 추적 API나 구현 근거 없이 창을 이동하거나 합성 마우스 이벤트를 주입하는 보정은 하지 않는다. 본 수정만으로 파란 커서 추적이 해결됐다고 단정하지 않는다.

### 상류의 포커스·투명 커서 보고와 확인된 범위

- [openai/codex #49175](https://github.com/openai/codex/issues/49175)는 순정 Windows 앱에서도 대상 창의 포커스를 벗어나면 파란 포인터가 멈추고, 일반 포인터가 보이지 않지만 클릭·hover는 동작하며 Esc도 포커스에 따라 달라지는 증상을 보고한다. 따라서 DevezVibe의 app-server 연동 누락만으로 원인을 단정하지 않는다.
- 같은 이슈의 [2026-10-05 갱신](https://github.com/openai/codex/issues/49175#issuecomment-5956749592)은 Chrome Remote Desktop 환경에서 `CURSOR_SHOWING`인 실제 커서 이미지가 투명했고 `SPI_SETCURSORS`로 일반 포인터가 보이게 됐다고 설명한다. 파란 포인터 추적은 별도로 미해결이다. 원격 입력·대상 창 권한·포커스는 구분해서 확인할 변수이며, 이 보고를 모든 물리 마우스 환경의 확정 원인으로 취급하지 않는다.
- [#37621](https://github.com/openai/codex/issues/37621)은 `SPI_SETCURSORS`가 성공을 반환해도 시스템 커서가 복구되지 않은 사례다. 복원 코드는 호출 반환값만 믿지 않고 공유 커서 이미지를 다시 검사하며, 성공한 뒤에도 조용한 관찰 구간을 둔다. 5초 한계까지 다시 투명해지거나 안정 상태를 확인하지 못하면 성공으로 숨기지 않는다. 다만 이 처리는 종료 후 복원 보강이며, 활성 캡처의 파란 포인터 추적을 고치는 기능은 아니다.
- 조사한 `@oai/sky` 0.7.11의 Windows native-pipe 클라이언트는 요청·응답·승인과 턴 메타데이터를 전달하고, `node_repl`의 broker는 바이트 단위 connect/write/close만 중계한다. 이 계층에 별도 물리 마우스 전달 API는 확인되지 않았다. `turn_ended`도 등록된 정리 callback의 오류·시간 초과를 성공으로 끝낼 수 있어 실제 복원 확인과 같지 않다.
- `@oai/cua-repl` README는 선택한 `cua_node` 런타임의 plugin·도구·hook을 함께 사용하도록 설명한다. 런타임 혼용 여부는 확인할 가치가 있지만, 조사 환경은 local Linux 번들로 사용자의 Windows 배포판과 동일하다고 간주하지 않는다. 원격 입력의 Esc는 주입 입력일 수 있으므로 물리 입력 전용 리스너의 해결 범위와도 구분한다.

실기기 확인은 배포와 구분해 수행한다. 일반·고 DPI·다중 모니터에서 물리 마우스 추적, 다른 앱 포커스의 Esc, 에이전트가 입력한 Esc, 길게 누른 Esc 뒤 새 턴, 동시 대화, 정상 완료·실패·provider 변경·앱 종료를 각각 확인한다. 커서 복원 뒤 사용자 설정이 유지되는지와 다른 활성 세션의 오버레이를 지우지 않는지도 확인한다. Linux 단위 검사와 Windows 교차 컴파일은 이 실기기 검증을 대신하지 않는다.

### 순정 CLI와 실행 경로 비교

- 순정 CLI에서 파란 커서 추적이 정상이라면 상류 이슈와 증상이 같다는 이유만으로 네이티브 헬퍼 자체의 문제로 결론 내리지 않는다. [Codex 0.163.0 TUI](https://github.com/openai/codex/blob/rust-v0.163.0/codex-rs/tui/src/app_server_connection.rs)도 app-server를 사용하며 Windows에서는 기존 로컬 daemon에 연결할 수 있다. 프런트엔드의 `codex --version`뿐 아니라 실제 요청을 받는 app-server·MCP·헬퍼의 실행 파일과 환경을 비교한다.
- Vibe는 Windows의 `.cmd`·`.bat`를 발견하면 인접 `codex.js` 또는 추정한 vendored `codex.exe`로 바꿔 실행했었다. [공식 npm 실행기](https://github.com/openai/codex/blob/rust-v0.163.0/codex-cli/bin/codex.js)는 `require.resolve`로 선택한 플랫폼 패키지를 사용하고 관리 설치 환경값을 준비한다. 선택된 패키지의 실행 파일이 없는데 오래된 legacy 파일만 남은 경우와, package.json 없는 중첩 실행 파일 옆에 정상 hoisted 패키지가 있는 경우에 두 구현의 선택이 달라지는 것을 격리 fixture로 재현했다. 이 차이는 확인된 실행 계약 결함이지만 해당 환경값이 커서 추적을 직접 바꾼다는 증거는 아니다.
- 이제 선택한 실행기를 그대로 실행해 공식 패키지 선택과 사용자 shim의 환경 설정을 보존한다. 명시한 `.exe`도 바꾸지 않는다. Windows 배치 인자 처리는 Rust 표준 라이브러리의 배치 전용 escaping을 사용하고, 뒤에 추가하는 `-c`와 공백·따옴표가 있는 인자도 같은 경로로 보낸다.

### 배치 실행기의 인자 한계

- Rust는 `.cmd`·`.bat` 인자에 줄바꿈이 있으면 실행 전에 `batch file arguments are invalid`로 거부한다. `toml::Value`의 Display는 줄바꿈이 든 문자열을 여러 줄 문자열로 쓰므로 `-c` 값에 쓰지 않는다. JSON 문자열 escape는 TOML 기본 문자열과 호환되어 `inline_toml`이 한 줄로 만든다(1.11.24).
- `cmd.exe`는 명령줄 전체가 8,191자를 넘으면 `The command line is too long`으로 끝나며, dvz에는 `app-server 연결이 종료되었습니다`로만 보인다. 관리자 권한 덮어쓰기의 `cua_repl` 전체 복사가 번들 env `NODE_REPL_TOOL_OVERRIDES` 때문에 약 10,400자였다.
- 덮어쓰기가 한도를 넘을 때만, 실행기가 공식 npm 셈이면 셈이 하던 `node codex.js`를 직접 실행한다. 셈 본문에 `"%dp0%\node_modules\@openai\codex\bin\codex.js" %*`가 있고 그 파일이 있어야 한다. 사용자 정의 배치 실행기는 그대로 두고 덮어쓰기를 모두 생략한다(1.11.25). 위 「선택한 실행기 유지」 원칙의 유일한 예외다.
- 긴 `-c` 값을 손으로 검증할 때 PowerShell 5.1은 네이티브 인자 속 따옴표를 깨뜨려 엉뚱한 하위 명령 오류를 낸다. node `child_process.spawn`처럼 인자 배열을 그대로 넘기는 도구로 확인한다.
- 관리자 권한에서만 붙는 덮어쓰기는 일반 권한 검사로 드러나지 않는다. Codex 시작 오류를 볼 때는 권한 여부와 실제 넘긴 인자 길이·줄바꿈을 먼저 확인한다.

### 스킬 폴더 링크

- 사용자 PC에서 `~/.claude/skills/luna-loop`가 `~/.codex/skills/luna-loop`를 가리키는 정션일 수 있다. `npm/install-skills.mjs`가 두 곳에 차례로 설치하면 같은 표식 파일을 연달아 써서 `EPERM`이 날 수 있었다. 수정 전 스크립트로 다시 돌리면 성공해 일시 잠김으로 보며, 잠근 프로세스는 확인하지 않았다.
- 이제 실제 경로(`realpathSync.native`)가 이미 설치한 폴더와 같으면 건너뛴다(1.11.25). 스킬 폴더 문제를 볼 때는 `Get-Item`의 `LinkType`으로 링크 여부부터 확인한다.
- DevezCode 등 이미 실행 중인 GUI 호스트와 별도 터미널은 시작 시점의 `PATH`, `CODEX_HOME`, MCP별 `CODEX_CLI_PATH`, `SKY_CUA_NATIVE_PIPE*`가 다를 수 있다. 같은 머신이라는 사실만으로 같은 런타임이라고 취급하지 않는다. 비교 시 선택된 실행기, 실제 자식 실행 파일, plugin·`cua_node`·Sky 버전, direct-helper/native-pipe 모드, 대상 창 권한과 포커스를 구분한다. 콘솔 분리·작업 개체만으로 물리 마우스 훅이 차단된다고 단정하거나 권한을 넓혀 우회하지 않는다.

### 컴퓨터 조작 속도 비교와 오류 해석

- `@oai/sky`는 창 조회·화면 캡처·클릭·키 입력을 조작 서버에 전달하는 JavaScript 클라이언트다. 다음 행동을 선택하는 모델과 구분한다. 데스크톱도 Codex app-server·MCP를 사용하므로 MCP 경유 자체를 두 앱의 차이라고 설명하지 않는다.
- 비교할 때 실제 SDK 경로·Node 실행 파일·네이티브 파이프, Codex 버전, 해당 대화의 모델·추론 수준, 호출 횟수와 캡처 옵션을 확인한다. 최근 다른 대화의 설정과 대상 작업의 동일 조건 비교는 구분한다.
- SDK 함수 내부 시간, MCP 도구 왕복, 도구 호출 사이의 모델·네트워크·진행 처리, 화면 표시 시간을 따로 잰다. 대화 기록의 사용자 입력부터 최종 답변까지 걸린 시간을 순수 클릭 시간이나 순수 모델 추론 시간으로 바꾸지 않는다.
- 창 제목줄에 최소화 버튼 이름이 보여도 `no cached bounds`이면 위치가 확보된 것은 아니다. 같은 접근성 클릭을 반복하지 말고 최신 화면의 버튼 위치와 `screenshotId`를 확인한다. 창 이동·크기 변경 후 이전 좌표를 쓰지 않는다.
- `physical Escape` 중단 문구는 도구가 보고한 사유다. 사용자가 직접 키를 눌렀다는 독립 증거로 취급하지 않으며, 도구의 컴퓨터 조작 중단 경계는 유지하되 모델 턴까지 자동으로 중단하지 않는다.

## Claude Computer Use(`devez-computer`)

- 번들 Claude Code CLI(2.1.292)에도 내장 `computer-use` 서버 코드가 있지만 SDK 빌드에서는 활성화 조건이 꺼져 있고 기본값이 macOS다. 켜는 방법을 찾지 말고 브리지의 자체 MCP 도구(`mcp__devez-computer__computer`)를 고친다. 문서의 `BetaAbstractComputerToolset20260801`은 Messages API 루프 전용이라 Agent SDK 세션에 넣을 수 없다.
- 도구는 따로 묻지 않고 세션 권한 모드를 따른다. 사용자가 Codex처럼 묻지 않기를 요청해(2026-10-08) 자체 승인 창을 없앴으므로 다시 넣지 않는다. 사람에게 묻는 경우는 default 모드의 일반 권한 카드뿐이다.
- 한 번에 모니터 하나를 다룬다. `screenshot`의 `display`로 전환하고, 이후 좌표·확대는 마지막으로 찍은 모니터 기준이다. 모든 모니터를 한 장에 담으면(개발 PC 4대, 5760×2168) 1280 폭으로 줄였을 때 읽을 수 없다. 기본 CLI의 `computer-use` 서버도 `switch_display`로 전환한다.
- 기본 CLI는 auto·bypass 모드에서도 `computer-use` 도구를 일괄 허용하지 않고 auto 판정기로 넘긴다. 사람에게 매번 묻지는 않는다.
- Claude Code는 MCP 이미지 결과를 `~/.claude/projects` 아래에 저장하고 도구 결과에 `[Image: source: …]` 문구를 덧붙인다. 브리지는 호스트로 보내기 전에 이미지 데이터를 지운다.
- 사용자 화면을 모델에 보내지 않고 검증한다. 도우미는 화면 변화가 없는 `displays`·`cursor`·`shot`·제자리 `move`만 직접 실행한다. 도구가 묻지 않으므로 auto 모드의 실제 모델 턴은 전체 화면을 보낼 수 있다. 모델 턴과 클릭·입력 시험은 사용자 동의 없이 하지 않는다.

### 2026-12-21 개선과 실측

- 측정(화면 캡처 없이): 도우미 시작 약 0.5초(최초 1회, `Add-Type` 컴파일), 명령 왕복 0.03ms, 합성 비트맵 기준 축소와 JPEG 인코딩은 1080p 약 26ms, 4K 약 65ms였다. 로컬 처리는 병목이 아니고, 지연은 모델 왕복과 auto 모드의 호출별 검사에서 생긴다.
- 비교 근거: Anthropic `computer-use-demo`는 동작마다 2초 뒤 스크린샷을 돌려주고 `scrot -p`로 커서를 함께 찍는다. Windows-MCP는 읽기 도구에 `readOnlyHint`를 붙이고, 모달 대화상자에 막힌 클릭을 경고하며 입력 뒤 포커스 이탈을 검사한다. 번들 CLI의 내장 서버에는 `computer_batch`가 있다. cua는 확인하지 못했다.
- 추가한 동작: `computer` 도구의 `action: "batch"`(`actions` 최대 20개, 첫 실패와 중단, 세션 종료에서 멈추고 남은 개수를 알림), 스크린샷에 마우스 커서 그리기, 입력이 실제로 나간 뒤 1.5초 안의 스크린샷은 96x54 회색 표본 두 장이 같아질 때까지 대기(첫 표본 250ms, 간격 150ms, `performance.now()` 기준), 비활성 창(모달 대화상자)이나 더 높은 무결성 수준(관리자, 시스템) 창으로 가는 누름, 휠, 키, 문자 입력은 보내기 전에 오류로 거부. 놓기 이벤트는 버튼이 눌린 채 남지 않도록 검사하지 않는다.
- batch를 별도 도구(`computer_batch`)로 두지 않은 이유: 사용자가 `mcp__devez-computer__computer`에 건 허용, 거부 규칙과 "다시 묻지 않기"가 새 도구 이름에는 적용되지 않아, 거부한 조작이 batch로 실행될 수 있었다(2026-12-21 검수 지적).
- 실패 결과: 오류 결과는 첫 텍스트만 읽힐 수 있어 실패 문장을 맨 앞에 두고 앞서 성공한 동작은 그 뒤에 붙인다. 중단되면 `left_mouse_down`으로 누른 버튼을 놓고, 턴 종료(`finishTurn`)와 세션 종료(`closeLiveSession`)도 버튼을 놓고 커서를 숨긴다. 버튼 상태는 누름을 보내기 전에 기록하고, 해제는 도우미가 죽었으면 새로 띄워서라도 보낸다. 더블클릭, 반복 키, 여러 칸 스크롤이 중간에 거부되면 "N of M ... went through"로 일부 실행을 알린다. 보조키(Alt, Win 등)를 쥔 클릭, 스크롤, 드래그는 보조키를 누르기 전에 `check`로 대상 창을 먼저 검사한다. 거부된 클릭 앞뒤로 Alt만 눌렸다 떼지면 메뉴가 열리기 때문이다. 입력 시각과 커서 표시는 입력 명령이 실제로 나간 동작에만 기록한다. 오류 문장의 창 제목은 60자로 자르고 `(window title "...")`로 표시한다.
- 스크린샷 상한: 세션의 모든 에이전트가 같은 크기를 쓴다. 메인 모델(`streamModel`)이 Claude 4.7 이후이고 그 턴에 응답한 모델(하위 에이전트 포함, `assistant`와 `message_start`의 `model`)이 모두 4.7 이후면 1920x1080, 아니면 1280x800이다. 이전 모델은 1568 토큰을 넘는 이미지를 스스로 줄여 클릭 좌표가 어긋나므로 모르는 모델은 작은 쪽을 쓴다. 하위 에이전트 첫 응답이 첫 computer 호출보다 늦게 처리될 수 있는 경쟁은 남아 있다(shortcut 주석).
- 에이전트별 크기를 두지 않은 이유: MCP 처리기에서 호출한 에이전트를 확실히 알 방법이 없다. PreToolUse 훅의 `agent_id`를 마지막 값으로 기억하면 메인과 하위 에이전트가 동시에 쓸 때 서로의 크기로 좌표를 바꿔 엉뚱한 곳을 누른다(2026-12-21 재검수 지적). 호출 메타의 `claudecode/toolUseId` 전달 여부는 확인하지 못했다.
- 좌표 기준: 호출이 시작될 때까지 성공한 스크린샷의 크기와 모니터(`computerCallView`)가 지금과 다르거나, 이 브리지 세션에서 아직 스크린샷이 없으면(재개한 세션의 이전 스크린샷) 좌표 동작과 `cursor_position`, `zoom`을 거부하고 새 스크린샷을 요구한다. batch 안의 스크린샷은 모델이 아직 보지 못했으므로 같은 batch의 뒤 동작 기준이 되지 않는다.
- 남은 경쟁(shortcut): 기록이 세션에 하나라, 턴 중간에 이전 모델 하위 에이전트가 크기를 바꾸고 자기 스크린샷을 찍으면 메인 에이전트의 옛 크기 좌표가 통과한다. 호출을 에이전트에 연결할 수 있게 되면(호출 메타의 tool_use_id) 에이전트별로 바꾼다.
- 에이전트 커서: 마우스, 키, 문자 입력 뒤 도우미가 실제 포인터 위치에 주황 화살표(시스템 화살표의 1.25배)를 클릭이 통과하는 최상위 레이어드 창으로 띄운다. 별도 STA 스레드의 메시지 루프가 창을 소유하고, `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)`로 스크린샷과 안정 대기 표본에서 빠진다. 턴이나 세션이 끝나면 숨기고, 안전장치로 마지막 입력 60초 뒤에도 숨긴다. 커서 표시가 실패해도 입력 결과에는 영향이 없고 이후 표시만 멈춘다. 캡처 제외를 지원하지 않는 Windows(10 2004 이전)에서는 커서가 Claude의 스크린샷에 찍혀 대상을 가리므로 표시하지 않는다. 2026-12-21 실제 창 확인: 표시됨, 핫스폿의 `WindowFromPoint`가 커서 창을 돌려주지 않음(입력 대상 검사에 영향 없음), 캡처 제외 0x11, 숨김 정상. 화면 녹화 도구에서 빠지는지와 다른 DPI 모니터에서의 크기는 확인하지 않았다.
- 무결성 판정 실측(2026-12-21): `runas /trustlevel:0x20000`은 무결성이 High로 남아 시험에 쓸 수 없다. 탐색기로 실행한 배치 파일(Medium, 8192)에서는 같은 사용자의 관리자 프로세스 토큰을 직접 읽어 12288로 판정했고, 시스템 서비스 약 170개는 `OpenProcess`부터 접근 거부였다. 접근 거부를 상위 권한으로 간주하면 다른 사용자로 실행한 같은 수준의 앱까지 거부하므로, 읽지 못한 수준은 알 수 없음(-1)으로 두고 통과시킨다.
- 명령줄 한도 주의: C# 도우미를 `-EncodedCommand`에 통째로 넣으면 UTF-16 base64로 약 2.7배가 되어 원문 약 12,000자부터 Windows 명령줄 한도(32,767자)를 넘고 `spawn ENAMETOOLONG`으로 도우미가 아예 뜨지 않는다. C# 원문은 환경 변수 `DEVEZ_DESKTOP_SOURCE`로 넘기고, 자체 검사가 인코딩된 명령 길이를 30,000자 이하로 확인한다.
- 미검증: 실제 화면 캡처와 스크린샷 속 커서, 실제 화면의 안정 대기, 모달 창과 관리자 창에 실제로 클릭했을 때의 거부, 실제 모델 턴의 batch 사용과 1080p 토큰 효과. C# 함수는 합성 비트맵과 프로세스 목록으로만 시험했다(`Thumbnail`, `DrawCursor`, `Integrity`).

## 질문 모서리 보정과 일반 이미지 출력의 차이 — 2026-09-10

- DevezVibe `c9a0250`과 DevezCode `9bb5b95`는 2026-09-09에 각각 모서리 보정을 추가했다. DevezCode `a9321df`에는 해당 보정의 1.26.26 배포 버전 변경이 있다. 원격 배포 상태는 이 조사에서 조회하지 않았다.
- Vibe의 `src/input_hub.rs::query_graphics`는 Windows Terminal 환경과 Sixel 지원 응답을 확인하며, `src/terminal_graphics.rs`는 모서리 한 칸을 3색 Sixel로 만든다.
- DevezCode의 `Resources/Terminal/web/devez-question-corners.js`는 Sixel을 해석하지 않는다. 특정 문자·RGB 조합을 찾아 CSS 배경으로 모서리를 덮으며 `terminal.html`에서 설치한다. 일반 JPG 출력 기능으로 간주하면 안 된다.
- 현재 구조에서 응답 영역에 일반 JPG를 표시하려면 Vibe의 이미지 전달·출력과 DevezCode의 이미지 수신·렌더링을 모두 확장해야 한다.

## Codex 비동기 질문의 호스트 대기 상태 — 2026-09-10

- 비동기 질문은 제공자 턴이 종료되어도 `AppState.awaiting_input()`이 참이다. `busy=false`만 호스트에 전달하면 DevezCode가 대기 표시를 지우고 완료로 처리한다. `src/devezcode.rs`는 미응답 질문도 호스트의 `running` 상태로 유지한다. 실제 제공자 `busy` 값은 바꾸지 않는다.
- DevezCode의 `MainWindow.xaml.cs`는 UI 큐에서 이벤트를 처리할 때 `ReadRoomActivity`·`ReadRoomWaiting`으로 최신 파일을 다시 읽는다. `idle+waiting`을 보내는 구버전 Vibe도 질문을 유지하며 완료 알림을 보류한다. 질문 해제 후 유휴 상태는 완료 한 번으로 처리한다.
- 수정 전 회귀 검사에서 비동기 질문의 `busy` 파일이 `idle`로 바뀌는 실패를 재현했다. 호스트 검사에서도 역순 이벤트로 `IsBusy`·`IsWaitingChoice`가 모두 거짓이 되는 실패를 재현한 뒤 수정했다.
- 검증: 일반 Rust 검사 1,295개 통과(14개 기본 제외). 추가 수명주기 검사에는 동기·비동기 각각 답변·취소·전송 실패·연결 종료 8개 경로와 중복·100회 대기 틱이 포함된다. 실제 `live_codex_async_question_recovery`도 통과해 Astra 질문 수신·10초 대기·답변 전달·대화 복원을 확인했다.
- `node scripts/test-devezcode-question-state.mjs`는 형제 DevezCode 저장소의 실제 상태 파일 읽기·이벤트 처리·완료 및 대기 알림 판정 코드를 독립 .NET 실행 파일로 검사한다. 재점검 후 구버전 상태 조합·정순·역순·중복·답변·취소·늦은 종료 및 대기 이벤트·복원·압축·짧은 턴·파일 잠금·손상·실제 FileSystemWatcher 원자적 교체 수신까지 15개 시나리오가 통과했다. UI 큐와 타이머는 결정적으로 재생하며 실제 WPF 화면 검사가 아니다. 새 상태 파일은 무작위 시험 방에만 만들고 종료 시 제거한다. 앱 전체를 재시작하거나 상태 감시 서비스의 `Start()`를 호출하지 않는다.
- 재점검에서 UI 처리 전에 끝난 짧은 턴의 완료 기록 누락과, 최신 파일이 잠겼을 때 과거 이벤트를 적용하는 문제를 추가 재현했다. 서비스가 상태 읽기·변경 판정·이벤트 발행을 직렬화하고 같은 상태의 중복 발행을 생략한다. UI는 이미 관측된 턴 시작을 완료 판정에 보존하며, 읽기 실패·손상 시 서비스가 마지막으로 정상 수신한 상태를 사용한다. 빠른 턴은 running이 한 번 관측된 경우를 검사하며 파일 감시가 모든 중간 상태를 놓친 경우까지 보장하지 않는다. Rust 전체 검사도 1,295개 재통과했다.
- 실행 중인 DevezCode 내부 세션이므로 호스트 전체 빌드·재시작·커밋·푸시는 보류했다. 화면 자동화는 native pipe 연결이 `os error 2`로 실패해 실제 앱 화면은 미확인이다. 두 제품 모두 아직 미배포다.
- 이후 사용자의 배포 요청으로 사전 검증을 진행했다. 실행본이 `%LOCALAPPDATA%/DevezCode/DevezCode.exe`임을 확인하고, 설치 경로와 분리한 `%TEMP%/devezcode-question-release-preflight`에 전체 Release 빌드를 수행해 경고·오류 0개로 통과했다. 호스트 15개 시나리오 및 기존 터미널 우클릭 12개 검사도 통과했다. 앱 종료·재시작과 실제 화면 검증은 하지 않았으며, 업데이트 노트 승인 전이라 버전 변경·게시도 하지 않았다.
- 최종적으로 사용자 승인 노트 한 문장만 넣어 Devez Vibe 1.8.23(`6274aad`)과 DevezCode 1.27.2(`bc39aaf`)를 커밋·푸시·배포했다. 공개 패키지·설치 파일·델타 복원 해시와 노트 일치를 검증했다. Vibe는 전역 및 관리 실행 버전도 전환했다. 실행 중인 DevezCode 프로세스는 유지했으며, 호스트 수정은 앱의 정상 업데이트 적용 후 사용된다. 실화면 검증은 미수행이다.

## cmd.exe 검색 명령의 리디렉션 주의

- `cmd.exe`에서는 정규식의 `>`·`&`가 셸 리디렉션·명령 구분으로 해석될 수 있다. 역슬래시는 셸 이스케이프가 아니므로 검색식에 넣지 말고, 셸 메타 문자가 없는 검색어와 `rg -e` 여러 개를 사용한다. 2026-09-09 비교 점검 중 브리지 파일이 비워져 직전 검증 실행 파일의 `include_str!` 원문으로 복구한 사례가 있다.

## ConPTY 입력 변환

자판 대응이 없고 문자 분류상 알파벳도 아니며 전각도 아닌 문자는 ConPTY가 Alt 코드 키 이벤트로 합성할 수 있다. `crossterm`에서는 이 입력이 누름 없이 놓기 이벤트 하나로 도착하므로, 호스트와 `dvz` 사이의 사설 표식 문자는 놓기 이벤트만 와도 문자 입력으로 처리해야 한다.

한글 자모와 완성형 음절은 일반 누름·놓기 흐름으로 들어온다. 사설 표식 예외를 전체 문자 입력에 넓히지 않는다.

외부 터미널(Windows Terminal·conhost)에서는 한글 IME가 조합에 쓴 키의 누름을 가져가고 놓기만 통과시키며, `crossterm`은 놓기 이벤트의 빈 문자를 자판 배열로 되살려 영문 놓기 이벤트로 전달한다. 누름 없는 놓기를 Alt 코드로 보고 누름으로 되돌리면 음절 뒤에 마지막 키의 영문이 덧붙으므로, 외부 터미널에서는 ASCII 문자의 홀로 온 놓기를 되돌리지 않는다. DevezCode 호스트 경로는 텍스트를 직접 보내므로 이 규칙을 적용하지 않는다.

외부 터미널은 조합 미리보기를 스스로 그리며 커서가 놓인 셀의 속성을 쓴다. 커서 오른쪽 빈칸이 크롬 색(`chrome_tone`, 모델 색)이라 조합 중인 한글이 모델 색으로 보였다. 프레임 끝에서 SGR 전경색을 일반색으로 바꾸는 방법은 효과가 없었고, 컴포저 꼬리 빈칸의 tone을 `Tone::Plain`으로 바꾸는 방식으로 대응했다. DevezCode 경로는 `devez-preedit-v2`로 조합을 넘겨받아 앱이 직접 그리므로 영향이 없다. 외부 터미널 실화면 확인은 미수행이다.

출력 재생 중 한글·이모지·폭 계산이 어긋나는 문제는 `.knowledge/한글-글리프-깨짐-진단.md`를 따른다.

### 컴포저 글자 입력 경로

실제 앱에서 컴포저에 친 일반 글자는 `handle_key`의 `KeyCode::Char` 분기가 아니라 붙여넣기 분류 버퍼(`src/paste.rs`)를 거쳐 `handle_buffered_composer_text`로 들어온다. 글자 입력 때 초기화할 상태는 세 경로가 함께 쓰는 `insert_composer_text`에 둔다. `KeyCode::Char` 분기에만 두면 `handle_key`로 글자를 넣는 단위 검사는 통과하고 실제 입력에서는 적용되지 않는다. 2026-10-07에 Esc로 닫은 `$` 목록이 같은 글자를 다시 쳐도 열리지 않던 문제가 이 원인이었다.

## Windows 단어 삭제 경계

Windows 11 메모장은 RichEdit의 단어 단위를 사용한다. 컴포저의 `Ctrl+Backspace`도 가로 공백, 문단 끝, 영숫자, 문장부호를 각각 한 단위로 지우고 선택 영역이 있으면 이를 먼저 지운다. 한글 IME가 한 번의 입력 직후 만드는 `Repeat`는 200ms 동안 억제하되, 그 뒤 도착하는 실제 키 반복은 계속 처리한다. 이미지 자리와 접힌 붙여넣기는 메모장에 없는 컴포저 단위로 한 번에 하나씩 지운다.

## 호스트 재배선 뒤 상태줄만 빈 채 남는 증상

DevezCode는 재배선·커튼 걷기 뒤 화면을 ConPTY 재방출로 복원하고, 크기가 그대로면 행 수를 1줄 줄였다 되돌리는 킥으로 재방출을 만든다. 이 왕복은 알림 크기가 결과적으로 같아 차분 갱신만 도는데, 화면에서는 행이 빠질 수 있다. 값이 자주 바뀌는 컴포저·스피너는 다음 프레임에 복구되지만 값이 멈춰 있는 상태줄은 사용자가 창 크기나 사이드패널을 건드릴 때까지 빈 채로 남는다.

커서 위치로 외부 화면 쓰기를 감지하는 복구 장치는 이 경로를 잡지 못한다. 킥이 커서를 제자리로 되돌리기 때문이다. 그래서 터미널이 알린 리사이즈는 크기 변화가 없어도 항상 재배치를 무장시킨다. 폴링으로 읽는 크기에는 이 규칙을 넓히지 않는다. 매 틱이 전체 재도색이 된다.

## 배치 파일 안의 PowerShell 본문

- 구분 표식을 찾을 때 명령줄에 적힌 표식이 먼저 잡힐 수 있으므로 첫 위치가 아니라 마지막 위치를 기준으로 본문을 분리한다.
- 파일이 LF로만 저장되면 `cmd`가 `exit /b` 뒤의 PowerShell 본문까지 명령으로 실행할 수 있으므로 혼합 배치 파일은 CRLF로 저장한다.

## 실기기 그래픽 시험 실행 — 2026-09-11

Sixel 모서리 관련 `#[ignore]` 시험(`live_native_terminal_metrics`, `live_native_question_corners`)은 세션 안에서 못 본다. `wt.exe -w new cmd.exe /c <배치>`로 새 창을 띄워 실행한다.

- **표준 출력을 파일로 돌리지 않는다.** `query_graphics`는 `io::stdout().is_terminal()`을 먼저 보므로 `> log.txt`를 붙이면 감지가 통째로 꺼지고 시험이 0.00초 만에 실패한다. 결과는 `DEVEZ_GRAPHICS_TEST_RESULT` 파일로 받는다.
- 창 안의 그림은 화면 캡처(`CopyFromScreen`)로 확인한다.
- 이 PC의 Windows Terminal에서 확인된 값: DA1이 Sixel(4)을 보고하고 셀 크기는 10×20 픽셀이며, 답변 카드의 위·아래 모서리 한 칸이 실제로 Sixel로 그려진다.
- 그려진 모서리의 청록은 글리프 쪽보다 1/255 밝다. `corner()`가 팔레트를 퍼센트로 적는 양자화 때문이며 눈으로 구분되지 않는다. 색이 한 단계 다르다는 이유로 버그로 보지 않는다.

## ConPTY로 실제 화면 시험 — 2026-10-12

사용자 창을 건드리지 않고 dvz 화면 동작(키 입력·셸·선택 창·마우스 클릭)을 확인할 때 쓴다.

- 임시 폴더에 venv를 만들어 `pywinpty`와 `pyte`를 설치하고, `winpty.PtyProcess.spawn([exe, ...])`로 dvz를 띄운 뒤 읽은 출력을 `pyte.Screen`에 먹여 화면 글자를 덤프한다. 명령은 문자열이 아니라 인자 목록으로 넘긴다(따옴표 붙은 문자열은 실행 파일을 찾지 못한다). 콘솔 출력은 `sys.stdout.reconfigure(encoding="utf-8")`로 바꿔야 `•` 등에서 cp949 오류가 나지 않는다.
- **디버그 빌드는 시작 직후 `thread 'main' has overflowed its stack`으로 죽는다**(1.9.47 HEAD에서도 같다). 화면 시험은 `cargo build --release` 결과로 한다. 단위 시험은 디버그로 통과하므로 이 증상만으로 회귀라고 보지 않는다.
- 띄울 때 `APPDATA`를 임시 폴더로 바꾸면 설정·`prompt-history.jsonl`이 사용자 것과 분리되고, Claude 구독 로그인과 Codex 로그인은 그대로 쓴다. 입력 가능 시점은 화면에 `Tab: Cycle`이 보일 때다.
- 키는 VT로 보낸다: Esc `\x1b`, ↑ `\x1b[A`, Ctrl+R `\x12`, Alt+Enter `\x1b\r`, Shift+Tab `\x1b[Z`, 마우스 왼쪽 클릭 `\x1b[<0;열;행M` 뒤 `\x1b[<0;열;행m`(1부터). SGR 마우스 클릭은 dvz의 링크 클릭까지 전달된다. 한글 IME 자모가 붙은 Ctrl 조합은 보낼 수 없다.
- ConPTY로 보낸 Ctrl+C는 누름 뒤 놓기 이벤트도 온다. 대기 중 키를 따로 처리하는 곳에서 놓기를 미뤄 두면 뒤늦게 기본 처리(종료 안내 등)가 켜진다.
- 글자를 보낸 직후 0.15초 안에 Enter를 보내면 제출되지 않고 줄바꿈으로 들어간 사례가 있었다(원인 미확인). 입력과 Enter 사이에 0.5초 이상 둔다.
- 사용자가 띄운 dvz(`%LOCALAPPDATA%\DevezVibe\versions\...\dvz.exe`)가 함께 돌고 있을 수 있으니 프로세스 정리는 경로로 구분한다.
- DevezCode 세션 안에서 시험 dvz를 띄우면 `DEVEZCODE_ROOM_ID`·`DEVEZCODE_TRACKING_AGENT`·`DEVEZCODE_BRIDGE_*`·`DEVEZ_VIBE_SCREEN_LOG`가 상속돼 지금 쓰는 방의 상태 파일과 브리지에 기록할 수 있다. 상속 대신 최소 환경 블록을 넘긴다.
- 콘솔 프로그램이 `CreatePseudoConsole` 자식을 직접 띄울 때 `STARTF_USESTDHANDLES`와 빈 표준 핸들을 주지 않으면, 부모의 표준 출력이 리다이렉트된 경우 자식이 그 핸들을 물려받아 화면이 의사 콘솔이 아니라 부모 출력으로 샌다. 그 상태의 종료 시간 측정은 무효다. GUI인 DevezCode는 해당하지 않는다.

## DevezCode 세션 삭제 시 화면 멈춤 — 2026-10-12

- 판정은 DevezCode 쪽이다. 삭제(`MainWindow.RemoveSessionSubtree`)는 ConPTY·작업 개체 정리, 대화 파일 탐색·삭제, 설정·작업공간 저장(디스크 플러시 완료까지 대기), 이웃 탭 활성화(`ActivateSession`)를 모두 UI 스레드에서 동기로 실행한다.
- dvz 종료는 지연 요인이 아니다. dvz.exe에는 콘솔 종료 처리기가 없고 백엔드는 `CREATE_NO_WINDOW`로 의사 콘솔에서 분리된다. npm 래퍼 `dvz.js`가 `SIGHUP`을 구독하지만, 실제 체인(cmd → `dvz.cmd` → node `dvz.js` → dvz.exe)을 DevezCode `TerminalSession.Dispose` 순서로 닫아도 Windows 11 26200에서는 `ClosePseudoConsole`이 바로 반환됐다. 24H2 이전 Windows는 확인하지 않았다.
- 실사용 판별: `C:\devezLog\diag.log`에서 `CloseTerminal room=<삭제 방>`부터 다음 `ActivateSession begin`까지가 삭제 처리, 이어지는 `ActivateSession '<이웃>' took Nms`가 이웃 자동 활성화다. `UI-STALL: dispatcher blocked ~Nms`는 500ms 심장박동이 2초 넘게 밀린 구간이다. 그 구간의 `[web] [dbg] out` 양이 적으면 dvz 출력 폭주가 아니다.
- 당시 기록: 삭제 처리 43~416ms, 삭제 뒤 이웃 활성화 최대 1,030ms와 `UI-STALL` 2,687ms. 같은 `ActivateSession` 지연이 일반 탭 전환에서도 338회 중 23회 250ms를 넘었고 최대 6,143ms였다. 활성화 안에서 정확히 어느 호출이 막히는지는 계측이 없어 미확인이다.

## DevezCode 재개 인자와 기억된 모델 — 2026-09-23

- dvz는 세션마다 마지막 Claude 모델·추론 수준을 `session-routes.json`의 `claude_model`·`claude_effort`에 기억하고, 재개 때 `--model`·`--effort`가 없으면 그 값을 쓴다. 명시 인자는 기억값보다 우선한다.
- DevezCode는 DevezVibe 방을 띄울 때마다 방 콤보 값(`AgentRoomModel`)을 인자로 붙였다. 이 값은 세션 안 `/model` 변경을 따라가지 않아, 재개할 때마다 방을 만들 때 고른 모델로 되돌아갔다.
- DevezCode `db6d274`부터는 라우트 저장소에 있는 세션을 재개할 때 인자를 빼고, 새 세션과 dvz가 아직 모르는 포크 사본에만 콤보 값을 넘긴다. 방이 꺼진 동안 콤보만 바꾸면 다음 재개에 반영되지 않는다.
