# Antigravity 연결

Google Antigravity를 구독 로그인으로 쓰는 네 번째 provider다. 수정하지 않은 `agy` CLI를 `agy acp`로 띄우고 OpenCode와 같은 ACP 클라이언트(`src/open_code.rs`의 `AcpAgent`)로 통신한다. 아래 확인 결과는 2026-12-23, `agy` 1.6.3 기준이다.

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

## 이전 버전과 함께 쓰는 파일

`session-routes.json`과 `provider.toml`은 실행 중인 이전 버전도 읽는다. 이전 버전은 모르는 런타임 이름이 하나라도 있으면 `session-routes.json` 전체를 읽지 못하고, `antigravity:` 모델을 Codex 모델로 해석한다. 그래서 다음을 지킨다.

- 경로 파일에는 `Antigravity`를 쓰지 않는다(`stored_route`). 대화 id를 `agy_<세션 id>`로 만들어 `-r`이 기록 없이도 찾는다.
- 공용 기본 모델로는 저장하지 않고 `antigravity_default_model`에만 저장한다.

## 단축어

`/p`나 `/provider` 뒤에 `anti`·`agy`를 써도 전환된다. `/p`처럼 도움말, 사용법, 제안 목록에는 싣지 않는다(사용자 요청).

## 현재 제한

- `/resume` 목록에 나오지 않는다. `/status`에 보이는 대화 id로 `dvz -r agy_…`를 실행해야 다시 열린다.
- 다른 provider로 시작해 Antigravity로 옮긴 대화는 다시 열면 원래 provider로 이어진다.
- 사용량 표시, MCP·플러그인·스킬 관리, 이름 바꾸기, 진행 중 추가 지시는 지원하지 않는다.
- Pro·Ultra 구독의 한도 차감은 확인하지 못했다. 시험 계정은 무료 요금제였다.

## 다시 확인하는 방법

실제 화면은 [Windows 호스트 통합 주의사항](Windows-호스트-통합-주의.md)의 ConPTY 절차로 확인한다. 작업 트리에서는 `DEVEZ_VIBE_CLAUDE_BRIDGE`로 원래 저장소의 브리지를 가리켜야 Claude 연결 오류가 화면을 덮지 않는다.

`cargo test live_antigravity -- --ignored --nocapture`가 가장 저렴한 조합으로 승인 거절·허용, 재개 뒤 문맥 유지를 실제로 확인한다. 질문 세 번만큼 한도를 쓴다.
