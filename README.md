# TailDesk

내 테일넷(Tailscale) 안에서만 쓰는 원격 데스크톱. 크롬 원격 데스크톱과 달리 **원격 PC 에 누가 로그인해 있든**
(다른 사용자, 로그인 화면, 잠금 화면) 접속되고, 여러 기기가 동시에 붙을 수 있으며, 누가 붙어 있는지 보이고 끊을 수 있다.
AI 는 `taildesk` CLI 로 화면을 보고 조작한다. 접속 비밀번호는 없다 — 테일넷 주소(100.64.0.0/10, fd7a:115c:a1e0::/48)와
루프백만 받는다.

- 설계: [docs/DESIGN.md](docs/DESIGN.md) · 통신 규약: [docs/PROTOCOL.md](docs/PROTOCOL.md)

## 구성

| 구성 요소 | 위치 | 설치 결과 |
|---|---|---|
| 윈도우 에이전트 (서비스 + 세션 헬퍼) | `crates/agent-win` | `C:\Program Files\TailDesk\taildesk-agent.exe`, 서비스 `TailDesk` (자동 시작) |
| 맥 에이전트 | `crates/agent-mac` | `~/Applications/TailDesk Agent.app` + LaunchAgent `com.tndnjstl.taildesk.agent` |
| 안드로이드 에이전트 ("이 폰 원격 허용") | `crates/agent-android` + `apps/client-android/.../agent/` | TailDesk 앱에 포함 (`lib/arm64-v8a/libtaildesk_agent.so`) |
| 에이전트 공통 (서버·WebRTC·AI API) | `crates/agent-core` | (에이전트에 포함) |
| CLI | `crates/cli` | 윈도우 `C:\Program Files\TailDesk\taildesk.exe`(PATH), 맥 `~/.local/bin/taildesk` |
| 웹 클라이언트 | `client/` | 각 에이전트가 `http://<호스트>:47800/` 로 제공 + 앱에 번들 |
| 맥 클라이언트 | `apps/client-mac` | `/Applications/TailDesk.app` |
| 윈도우 클라이언트 | `apps/client-win` | `C:\Program Files\TailDesk\Client\TailDesk.exe` + 시작 메뉴 "TailDesk" |
| 안드로이드 클라이언트 | `apps/client-android` | `dist/TailDesk.apk` |
| TailDesk 서버 (랑데부·TURN 릴레이·접속 기록) | `crates/server`, `deploy/server` | han-ubuntu docker 컨테이너 `taildesk-server` (`http://100.115.34.104:47900/`) |
| 공용 규약 / 화면 인코딩 | `crates/proto`, `crates/media` | |

포트: 47800 (TCP: HTTP·WebSocket, UDP: WebRTC). 영상 H.264(하드웨어 인코더 우선 — 맥 VideoToolbox, 윈도우 Media Foundation,
안 되면 openh264), 소리 Opus(48kHz 스테레오), 데이터채널로 입력·제어·파일. 화질 '자동'은 네트워크 손실·지연에 맞춰 비트레이트·fps 를 조절한다.
서버(han-ubuntu): 47900/tcp (HTTP·WebSocket), 3478/udp+tcp (TURN), 49160-49200/udp (릴레이).

## 쓰는 법

- **접속**: 맥은 `TailDesk.app`, 윈도우는 시작 메뉴 "TailDesk", 폰은 TailDesk 앱. 어떤 브라우저에서든 `http://hp-windows:47800/` 도 된다.
  대시보드에 테일넷 기기와 각 PC 에 붙은 세션(누가·어떤 앱·AI 여부)이 보이고, [연결] / [보기 전용] / 세션별 [끊기].
- **원격 PC 쪽**: 누군가 붙어 있으면 화면 위에 배너("TailDesk 원격 연결 중 — 기기(사용자) [끊기]")가 뜬다. 배너는 원격 화면 영상에는 찍히지 않는다.
  배너의 [채팅]으로 시청자와 대화한다(새 메시지는 표시만 하고 포커스를 가져가지 않는다 — 답장 칸을 직접 눌러야 입력된다).
- **뷰어**: 위쪽 가운데 도구 막대 — 화면 선택, 보기 전용, 클립보드, 파일 보내기(원격 PC 사용자 '다운로드' 폴더로), Ctrl+Alt+Del,
  특수키, 소리 켬/끔·볼륨(기본 켬), 품질(자동/고화질/보통/저화질), 세션 목록·끊기, 전체 화면. 맥에서는 기본으로 Cmd→Ctrl, 오른쪽 Cmd→한/영.
  새 에이전트면 **파일 관리자**(원격 PC 폴더 탐색·내려받기(폴더는 zip)·아무 폴더로 올리기·새 폴더·이름 바꾸기·휴지통/삭제),
  **채팅**, **녹화**(webm, Safari 는 mp4), **원격 동작**(화면 잠그기·입력 차단(윈도우, 원격 PC 에서 Ctrl+Alt+Del 로 풀림)·에이전트 재시작),
  **클립보드 이미지** 주고받기도 된다.
- **폰**: 트랙패드 모드(한 손가락 이동·탭 클릭·두 손가락 탭 우클릭·두 손가락 스크롤·길게 눌러 끌기)와 직접 터치 모드, 핀치 확대, 소프트 키보드·특수키 줄.

## TailDesk 서버 (han-ubuntu, 선택)

없어도 직접 접속은 된다. 있으면:

- **기기 목록**: 에이전트가 서버에 상시 연결해 상태를 알리고, 대시보드는 서버의 목록을 먼저 쓴다 (`http://han-ubuntu:47900/` 에서도 대시보드가 열림).
- **접속 기록**: 대시보드 오른쪽 위 '접속 기록' — 누가·언제·어느 PC 에·얼마나·어떤 앱으로·서버 경유였는지. `taildesk history` 로도.
- **서버 경유 접속**: 직접 연결이 3초 안에 안 되면 서버를 거쳐 시그널링하고, 영상도 직접 UDP 가 안 되면 서버 TURN 으로 릴레이.
  설정 > TailDesk 서버 에서 서버 주소(자동/끔/직접 입력)와 연결 방식(자동·직접만·서버 경유·TURN 릴레이 강제)을 바꾼다.
- **설치 파일**: `http://han-ubuntu:47900/download/` (폰에서 APK 바로 설치).
- 에이전트의 서버 주소: 기본 `http://100.115.34.104:47900`, 환경 변수 `TAILDESK_SERVER` 또는 설정 파일의 `"server"` 로 바꾸고, 빈 문자열이면 끈다
  (윈도우 `%ProgramData%\TailDesk\config.json`, 맥 `~/Library/Application Support/TailDesk/config.json`).

```bash
scripts/deploy-server.sh              # 맥에서: 소스 보내기 → docker 빌드 → 재시작 → 확인 (설치 파일은 TAILDESK_DIST, 기본 dist/)
scripts/deploy-server.sh --status     # 컨테이너 상태 + /api/info
scripts/deploy-server.sh --logs       # 최근 로그
scripts/deploy-server.sh --restart    # 다시 시작만
# 우분투에서 직접: cd ~/taildesk/server && docker compose ps | logs -f | restart
```

## AI / CLI

```bash
taildesk hosts                                   # 테일넷 기기 + TailDesk 여부
taildesk --host hp-windows info                  # 상태(로그인 사용자, 화면, 접속자)
taildesk --host hp-windows shot --scale 0.5 -o /tmp/hp.png
taildesk --host hp-windows click 640 360 --scale 0.5   # 같은 배율 스크린샷 기준 좌표
taildesk --host hp-windows type "안녕하세요" ; taildesk --host hp-windows key ctrl+s
taildesk --host hp-windows sessions ; taildesk --host hp-windows kick <세션ID>
taildesk devices                                 # TailDesk 서버의 기기 목록 (서버 연결 여부)
taildesk history --device hp-windows             # 접속 기록
```

윈도우 PC 에 ssh 로 들어가서도 그대로 동작한다 (`ssh windows taildesk shot -o C:\tmp\s.png`) — CLI 는 에이전트 API 만 쓰므로
세션 0(ssh)에서도 콘솔 사용자의 화면이 찍힌다. AI 호출은 원격 PC 세션 목록·배너에 'AI' 로 표시되고(마지막 호출 후 60초),
끊으면 그 주소의 API 가 10분 차단된다.

## 빌드·배포 (맥에서)

```bash
# 공통: Xcode 라이선스 미동의 환경 → CommandLineTools 사용
source ~/.cargo/env; export DEVELOPER_DIR=/Library/Developer/CommandLineTools

scripts/deploy-win.sh            # 윈도우 에이전트+CLI 교차 빌드(llvm-mingw) → HP 에 설치/업그레이드
scripts/deploy-win-client.sh     # 윈도우 클라이언트 → HP 에 설치
scripts/install-mac-agent.sh     # 맥 에이전트 빌드·서명·설치 (--status, --uninstall)
scripts/install-mac-cli.sh       # 맥에 taildesk CLI 설치
apps/client-mac/build.sh && scripts/install-mac-client.sh
apps/client-android/build.sh     # → dist/TailDesk.apk (서명 키는 ~/.android/taildesk-release.*, 저장소 밖)
scripts/install-android-client.sh   # adb 로 연결된 폰이 있으면 설치

crates/agent-android/build-android.sh   # 안드로이드 에이전트 .so 만 (앱 빌드가 자동으로 부름, NDK 필요)

cargo test --workspace           # 단위·종단 시험 (가짜 데스크톱 testagent ↔ testclient, 소리·자동 화질 포함, 가짜 폰)
cargo test -p taildesk-agent-core --test chrome -- --ignored   # 실제 헤드리스 크롬 WebRTC 시험
cargo test -p taildesk-server --test chrome_relay -- --ignored  # 크롬 ↔ 서버 경유 + TURN 릴레이 강제
TAILDESK_TEST_SERVER=http://100.115.34.104:47900 cargo test -p taildesk-server --test chrome_relay -- --ignored  # 실제 서버로
cargo run --release -p taildesk-agent-core --example testagent -- --port 47833 --server http://100.115.34.104:47900
cargo run --release -p taildesk-agent-core --example testclient -- --url ws://100.115.34.104:47900/ws/<기기> --ice http://100.115.34.104:47900 --relay
```

윈도우 교차 빌드 도구: `~/.local/toolchains/llvm-mingw` (`.cargo/config.toml` 참고, C++ 런타임 정적 링크 → DLL 의존 없음).
`third_party/webrtc-dtls` 는 webrtc-dtls 0.11 에 "모르는 키 교환 그룹(크롬 158 의 X25519MLKEM768 등)은 건너뛰기" 패치를 한 것.
`third_party/opus` 는 libopus 1.5.2 공식 소스(`cc` 로 정적 빌드, 윈도우 교차 빌드도 같은 방식).

시험 클라이언트: `cargo run --release -p taildesk-agent-core --example testclient -- --url <호스트>:47800 --audio --seconds 10`
(소리 패킷·레벨), `--loss 0.15 --loss-start 3 --loss-secs 8` (인위적 손실 → 자동 화질 반응),
`--chat "글" --hold 60` (원격 PC 에 채팅 창을 띄우고 그동안 온 답장 출력),
`--block-input 30 --yes-really` (원격 PC 앞 키보드·마우스를 30초 막았다 풂. 클라이언트가 끊기면 에이전트가 바로 풂).
윈도우의 배너·채팅 창은 캡처 제외(`WDA_EXCLUDEFROMCAPTURE`)라 `taildesk shot` 에 안 찍힌다 — 상태는 그 PC 세션에서 창을 직접 읽어 확인.

## 안드로이드 폰을 원격으로 (이 폰 원격 허용)

폰의 TailDesk 앱 대시보드 오른쪽 아래 **'이 폰 원격'** 칩 → 설정 화면에서:

1. **원격 허용** 을 켠다 → 화면 공유 창에서 **'전체 화면'** 고르고 **[시작]** (One UI 는 '한 개의 앱'이 기본값이니 바꿀 것).
2. **원격 조작 (접근성 서비스)**: [접근성 설정 열기] → 설치된 앱 → **TailDesk 원격 조작** 켜기.
   회색으로 막혀 있으면(APK 직접 설치 시 안드로이드 13+ 의 '제한된 설정') [앱 정보] → 오른쪽 위 ⋮ → **제한된 설정 허용** 후 다시.
3. **알림** 허용 (누가 보고 있는지 알림에 나오고 거기서 끊는다), **배터리 최적화 제외** (권장).
4. 다른 기기에서 `http://<폰 테일넷 이름 또는 IP>:47800/` 또는 대시보드에서 폰을 고른다. CLI 도 된다: `taildesk --host <폰> shot`.
   폰 에이전트도 TailDesk 서버에 등록되므로 폰이 LTE 에 있어도 서버 기기 목록에 보인다 (설정 화면 '자세히'에 서버 주소 표시).

adb 로 한꺼번에 (개발용, 폰을 직접 만질 수 없을 때):

```bash
P=com.tndnjstl.taildesk.client
adb shell pm grant $P android.permission.POST_NOTIFICATIONS
adb shell dumpsys deviceidle whitelist +$P
OLD=$(adb shell settings get secure enabled_accessibility_services)   # 기존 값 유지! (null 이면 비어 있음)
adb shell settings put secure enabled_accessibility_services "${OLD:+$OLD:}$P/com.tndnjstl.taildesk.agent.InputService"
adb shell settings put secure accessibility_enabled 1
adb shell am start -n $P/com.tndnjstl.taildesk.agent.AgentActivity   # 원격 허용 켜기 + 화면 공유 [시작]
```

한계:
- 화면 공유 동의는 **재부팅하면 다시 받아야 한다**(안드로이드 정책). 그동안은 접근성 스크린샷으로 **저속 화면**(초당 약 2장)이 나오고, 원격에서 그 화면으로
  '화면 공유 허용' 알림 버튼 → [시작]을 눌러 빠른 화면으로 바꿀 수 있다. 부팅 후 자동 시작은 설정에서 따로 켠다(기본 꺼짐).
- 잠금 화면의 PIN·비밀번호 칸, 은행 앱 등 `FLAG_SECURE` 화면은 안드로이드가 검게 가린다. 잠금 해제는 원격으로 하지 않는다.
- 접속자 목록은 IP 로 나온다(폰에 `tailscale whois` 없음). 폰 알림에서는 MagicDNS 이름으로 보인다.
- 폰 → 원격 클립보드는 안드로이드 10+ 제한 때문에 원격이 요청할 때·복사 버튼을 눌렀을 때 잠깐 투명 창을 띄워 읽는다.
- 소리 전송 없음. arm64 폰만.

## 맥 에이전트 권한

처음 설치하면 **시스템 설정 > 개인정보 보호 및 보안** 에서 'TailDesk Agent' 를 **화면 및 시스템 오디오 기록**, **손쉬운 사용** 에 켠다.
같은 인증서로 서명하므로 다시 빌드해도 유지된다. 권한이 없으면 대시보드에 경고로 표시된다.

## 알려진 한계

- 맥 에이전트는 로그인 화면(사용자 세션 밖)을 다루지 않는다.
- 소리는 원격 → 클라 한 방향(시스템 출력 소리)만. 마이크·클라 → 원격 소리는 없음. 맥은 macOS 13+ (ScreenCaptureKit 오디오).
- 자동 화질은 모든 시청자 공통 인코딩이라 가장 나쁜 시청자에 맞춰 모두 낮아진다.
- 송출 화면·품질은 같은 PC 를 보는 모든 시청자에게 공통.
- 브라우저/OS 가 먼저 가로채는 단축키(맥 Cmd+Tab 등)는 원격으로 갈 수 없다 (전체 화면 Keyboard Lock 시 일부 가능).
- 파일 내려받기: 안드로이드 앱은 받은 파일·녹화를 조각으로 휴대폰 **다운로드** 폴더에 바로 흘려 쓴다(앱의 저장 다리, 끝나면 토스트).
  저장 대화상자 API 가 없는 브라우저·앱(사파리, WKWebView, `http://호스트:47800` 같은 비보안 주소)은 파일을 메모리에 모았다가 저장한다.
- 안드로이드 폰 에이전트: 휴지통·원격 입력 차단·원격 재시작·원격 소리는 지원하지 않는다(바로 "지원 안 함"으로 답함, 소리 버튼은 "보낼 수 없음"). 화면 잠그기는 된다(접근성).
  채팅은 폰 알림으로 뜨고 알림에서 바로 답장한다. 파일 관리자는 앱이 읽을 수 있는 곳(앱이 만든 파일, 받은 파일 폴더 등)만 보인다(안드로이드 저장소 제한).
- 맥 에이전트는 원격 입력 차단을 지원하지 않는다. 채팅 기록은 에이전트 메모리에만 있다(재시작하면 사라짐).
