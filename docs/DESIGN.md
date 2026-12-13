# TailDesk 설계

자기 테일넷(Tailscale) 안에서만 쓰는 원격 데스크톱. 크롬 원격 데스크톱(CRD)을 기준으로 삼되, CRD 의 불편함
("그 PC 에서 특정 윈도우 사용자 + 크롬 로그인 상태여야만 접속 가능")을 없앤다.

## 목표

- **누가 로그인해 있든** 접속: 윈도우에서 mira 가 로그인해 있어도, 로그인 화면이어도, 잠금 화면이어도 보인다.
- 비밀번호 없음: **테일넷 주소(100.64.0.0/10, fd7a:115c:a1e0::/48)와 루프백만** 받는다. 인증·암호화는 Tailscale 이 한다.
- **다중 접속**: 폰과 맥북이 동시에 같은 PC 를 보고 조작한다 (모두 조작 가능, 원하면 보기 전용).
- **누가 붙어 있는지 보이고, 끊을 수 있다**: 원격 PC 화면 배너, 클라이언트 대시보드, CLI 모두에서.
- **AI 가 ssh·CLI 로 화면을 보고 조작**: `taildesk shot`, `taildesk click 100 200` …
- 클라이언트: 맥 · 윈도우 · 안드로이드 (모두 같은 웹 클라이언트를 감싼 얇은 앱). 에이전트: 윈도우 · 맥 · 안드로이드(폰).

## 전체 구조

```
 [클라이언트]                                   [에이전트 :47800]
 웹 클라이언트(TS) ─ WebSocket 시그널링 ───────▶  agent-core (Rust, 공통)
   ├ 맥 앱(WKWebView)      ◀──── WebRTC ────────    ├ HTTP API (AI/CLI/대시보드)
   ├ 윈도우 앱(Edge --app)   H.264 영상 + 데이터채널  ├ WebRTC 세션·팬아웃
   └ 안드로이드 앱(WebView)   (input/control/file)   └ DesktopLink ⇄ 플랫폼
 taildesk CLI ─ HTTP ─────────────────────────▶       ├ agent-win: 서비스 ⇄ (파이프) ⇄ 세션 헬퍼
                                                     ├ agent-mac: 같은 프로세스 (ScreenCaptureKit)
                                                     └ agent-android: JNI ⇄ Kotlin (MediaCodec·접근성)
```

- 기본은 중앙 서버 없이 직접: 기기 찾기 = `tailscale status --json`, 상대 확인 = `tailscale whois --json <ip>`.
  ICE 후보는 테일넷 주소만 (브라우저의 mDNS 후보는 prflx 로 해결).
- 선택: **TailDesk 서버**(han-ubuntu, 아래) — 기기 목록·접속 기록·서버 경유 시그널링·TURN 릴레이. 꺼져 있어도 직접 접속은 그대로.

```
 클라이언트 ──(1) 직접 ws://PC:47800/ws ───────────────▶ 에이전트
     │      └(2) 3초 안에 안 되면 ws://서버:47900/ws/{기기} ──▶ 서버 ══ 상시 연결(/agent) ══ 에이전트
     └── WebRTC: 테일넷 직접 UDP, 안 되면 서버 TURN(3478) 릴레이 ──────────────────────────▶
```

## 저장소 구성

| 경로 | 내용 | 담당 |
|---|---|---|
| `crates/proto` | 공용 규약 (시그널링·채널·API·데스크톱 명령/이벤트·IPC·키 이름·테일넷 판별) | 기반(완료) |
| `crates/media` | BGRA 축소·I420 변환, H.264 인코더(openh264), PNG/JPEG, 커서 PNG | 기반(완료) |
| `crates/agent-core` | 서버·게이트·whois·피어·WebRTC·세션·AI API·내장 클라이언트·가짜 데스크톱 | core |
| `crates/cli` | `taildesk` CLI | core |
| `crates/server` | TailDesk 서버 (랑데부·TURN·접속 기록·대시보드·설치 파일) + `deploy/server` (docker) | server |
| `crates/agent-win` | 윈도우 서비스 + 세션 헬퍼 + 설치 | windows |
| `crates/agent-mac` | 맥 에이전트 + .app 패키징 | mac |
| `crates/agent-android` | 안드로이드 에이전트 (JNI 공유 라이브러리, 앱에 포함) | android |
| `client/` | 웹 클라이언트 (TypeScript + Vite) | client |
| `apps/client-mac` | 맥 클라이언트 앱 (Swift, WKWebView) | shells |
| `apps/client-win` | 윈도우 클라이언트 (Rust, 127.0.0.1 서빙 + Edge 앱 창) | shells |
| `apps/client-android` | 안드로이드 클라이언트 (Kotlin, WebView) + 에이전트 쪽 Kotlin(`agent/`) | shells · android |
| `scripts/` | 빌드·배포 스크립트 | 각 담당 |

## 에이전트 공통 (agent-core)

- `0.0.0.0:47800`, `[::]:47800` 에서 HTTP + WebSocket. 들어온 연결의 원격 주소가 `proto::net::is_allowed` 가 아니면
  즉시 403/종료. (윈도우는 방화벽 규칙도 테일넷 주소로 제한)
- 세션 = WebSocket 하나 + RTCPeerConnection 하나. WebSocket 이 닫히면 세션 종료.
- 영상: H.264 트랙 **하나**를 모든 PeerConnection 에 붙여 팬아웃 (인코딩 1번).
  새 시청자 / PLI / `kf` 요청 → 플랫폼에 `KeyFrame` (500ms 에 1번으로 제한).
- 시청자 0→1: `StartStream`, 1→0: `StopStream`. 화면 선택·품질은 모든 시청자 공통(마지막 요청이 적용).
- 입력: 보기 전용이 아닌 세션의 `input` 채널 메시지를 `DesktopCommand::Input{display: 현재 화면}` 으로 넘김.
  세션 종료 시 `rel`(모두 떼기) 자동 전송.
- AI 세션: `/api/screenshot`·`/api/input`·`/api/clipboard` 호출을 주소별로 묶어 kind=`ai` 세션으로 보여줌
  (마지막 호출 후 60초 지나면 사라짐). AI 세션을 끊으면 그 주소의 API 호출을 10분 차단.
- 배너: 세션 목록이 바뀔 때마다 `Banner{sessions}` (AI 포함). 배너의 끊기 → `KickRequest{id}`.
- 파일: `file` 채널로 받은 파일을 `GetDownloadDir` 로 받은 폴더에 저장.
- 가짜 데스크톱(`testdesk`): 실제 플랫폼 없이 코어·클라이언트를 개발·시험하기 위한 움직이는 그림.

## TailDesk 서버 (server)

RustDesk 의 hbbs(랑데부)+hbbr(릴레이)를 내 테일넷 안에서. 바이너리 `taildesk-server`, han-ubuntu 에서 docker 컨테이너
`taildesk-server` (network_mode host, restart unless-stopped, `~/taildesk/server/`, 배포 `scripts/deploy-server.sh`).

- **랑데부**: 에이전트가 `/agent` 로 상시 연결(HostInfo·30초 하트비트·세션 시작/끝, 지수 백오프 재연결).
  레지스트리(이름·IP·OS·버전·상태·세션·마지막으로 본 시각)는 `devices.json` 에 남고, 서버 자신의 `tailscale status` 로
  TailDesk 가 없는 기기도 목록에 넣는다. 서버를 모르는 예전 에이전트는 `:47800/api/info` 로 확인해 보여 준다.
- **서버 경유 시그널링**: 클라가 `/ws/{기기}` 로 붙으면 서버가 `tailscale whois` 로 접속자를 확인하고 그 에이전트의 상시 연결로
  시그널을 중계한다. 에이전트 쪽은 시그널링 전송을 추상화(`SigSink`/`SigStream`)해 직접·경유가 같은 세션 코드를 쓴다.
- **릴레이**: webrtc-rs `turn` 크레이트로 내장 TURN (UDP 3478 + TCP 3478 — TCP 는 연결마다 STUN/ChannelData 프레이밍 어댑터),
  릴레이 포트 49160-49200, TURN REST 시간 제한 자격(HMAC, 3일). 테일넷·루프백이 아닌 상대로는 할당·중계 안 함 (열린 릴레이 방지).
  에이전트(webrtc-rs)는 UDP TURN 만 쓴다. 클라이언트는 `/api/ice` 를 받아 `RTCPeerConnection` 에 넣는다.
- **접속 기록**: `history.jsonl` (세션 시작·끝 한 줄씩, 5000건 상한, 4MiB 넘으면 다시 씀). 에이전트가 다시 붙으면 진행 중 기록을 맞춘다.
- 웹 대시보드(`client/dist` 내장, '접속 기록' 화면)와 `/download/` (APK·윈도우·맥 설치 파일).
- 데이터 폴더(`~/taildesk/server/data`): `turn-secret`(처음 실행 때 생성, 0600), `history.jsonl`, `devices.json`, `download/`.
- 보안: 테일넷 주소·루프백에만 바인드(tailscaled 가 늦게 떠도 IP_FREEBIND), 모든 HTTP/WS 요청과 TURN 패킷의 원격 주소를 다시 확인.

## 윈도우 에이전트 (agent-win)

`taildesk-agent.exe` 하나에 하위 명령:

| 명령 | 설명 |
|---|---|
| `install` | `C:\Program Files\TailDesk\` 로 복사(자신 + `taildesk.exe`), 서비스 `TailDesk` 생성(자동 시작, LocalSystem), 방화벽 규칙(47800/TCP·UDP 프로그램 규칙, remoteip=100.64.0.0/10,fd7a:115c:a1e0::/48), 시스템 PATH 추가, `SoftwareSASGeneration=1`, 시작 |
| `uninstall` | 위를 되돌림 |
| `service` | SCM 이 실행 (직접 실행 X) |
| `helper --pipe <이름>` | 서비스가 콘솔 세션에 띄우는 헬퍼 |
| `run` | 디버그: 콘솔 앱으로 코어 + 같은 프로세스 캡처 |

- **서비스(LocalSystem, 세션 0)**: agent-core 실행, 네트워크·WebRTC 담당. `WTSGetActiveConsoleSessionId` 를 감시해
  콘솔 세션이 바뀌면(사용자 전환·로그아웃·로그인) 헬퍼를 새로 띄운다.
- **헬퍼**: 서비스가 자기 SYSTEM 토큰을 복제 → `SetTokenInformation(TokenSessionId=콘솔)` →
  `CreateProcessAsUserW(lpDesktop="winsta0\\default")`. 그래서 **어떤 사용자가 로그인해 있든, 로그인 화면이든** 동작.
  - 입력 데스크톱 따라가기: `OpenInputDesktop` + `SetThreadDesktop` (Winlogon/UAC/잠금 화면 포함)
  - 캡처: DXGI Desktop Duplication (ACCESS_LOST·데스크톱 전환 시 재생성), 변화 없으면 마지막 화면 유지
  - 인코딩: `taildesk-media::H264Encoder` → 압축된 프레임만 파이프로
  - 커서: `GetCursorInfo` + 모양 → `CursorShape`/`CursorPos`
  - 입력: `SendInput` (W3C code → VK/스캔코드), 텍스트는 `KEYEVENTF_UNICODE`, Ctrl+Alt+Del 은 서비스가 `SendSAS`
  - 클립보드: 감시 + 쓰기
  - 배너: 항상 위 작은 창, `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 로 원격 화면엔 안 찍힘, 세션마다 끊기 버튼
- IPC: 이름있는 파이프 (SYSTEM 만 접근), `proto::ipc` 프레이밍(MessagePack).

## 맥 에이전트 (agent-mac)

- 사용자 LaunchAgent 로 로그인 시 시작. 서명된 `TailDesk Agent.app` (화면 기록·손쉬운 사용 권한 유지).
- 캡처 ScreenCaptureKit, 입력 CGEvent, 클립보드 NSPasteboard, 배너 NSPanel(공유에서 제외).
- 로그인 화면 지원은 범위 밖(사용자 세션 에이전트).

## 안드로이드 에이전트 (agent-android, "이 폰 원격 허용")

폰을 원격으로 보고 조작한다. 클라이언트 앱(`com.tndnjstl.taildesk.client`)에 같이 들어 있고, 앱의 '이 폰 원격' 화면에서 켠다.

```
 AgentService (포그라운드 서비스, Kotlin)            libtaildesk_agent.so (Rust, agent-core 그대로)
   ScreenCapture: MediaProjection → VirtualDisplay      ┌─ Agent: 코어 실행·재시작(3초→120초), 상태
     → MediaCodec(하드웨어 H.264, Surface 입력) ─push_frame▶ FrameAssembler: SPS/PPS 를 IDR 앞에, 키 대기
   InputService (접근성): 제스처·전역 동작·글자  ◀─poll(JSON op)─ OpQueue ◀ InputMapper ◀ DesktopCommand
   클립보드·화면 상태·세션 알림              ─event(JSON)─▶  DesktopEvent (displays·state·clipboard·kick)
```

- Rust 는 JVM 을 부르지 않는다. Kotlin 스레드("td-cmd")가 `nativePoll` 로 명령(op)을 가져가고, 프레임·이벤트는 Kotlin 이 밀어 넣는다
  (`NativeAgent.kt` ⇄ `jni_glue.rs`, 함수 11개). 모든 JNI 함수는 패닉을 잡는다.
- 영상: `MediaCodec` 하드웨어 H.264(Constrained Baseline), Surface 입력, `KEY_REPEAT_PREVIOUS_FRAME_AFTER` 로 화면이 그대로여도 프레임이 나온다.
  키프레임 요청 = `PARAMETER_KEY_REQUEST_SYNC_FRAME`, 비트레이트 = `PARAMETER_KEY_VIDEO_BITRATE`(즉시), fps·배율이 바뀌면 인코더를 다시 만든다.
  긴 변 최대 2400, 8의 배수, 인코더가 받는 크기로 줄인다. 회전·해상도 변경은 `DisplayListener` → VirtualDisplay `resize`.
- 화면 공유 동의(MediaProjection)는 한 번 쓰면 끝이고 재부팅하면 사라진다(안드로이드 정책). 동의가 없을 때는 **저속 모드**:
  접근성 `takeScreenshot`(API 30+) 을 약 0.4초마다 찍어 같은 인코더에 그린다. 저속 모드에서도 원격에서 보고 눌러 동의 창의 [시작]을 누를 수 있다.
- 입력(접근성 서비스 `InputService`):
  - 마우스 왼쪽 = 터치. 누른 채 움직이면 `continueStroke` 로 실시간 끌기(거절되면 뗄 때 한 번에), 짧게 = 탭, 오래 = 길게 누르기.
  - 휠 → 쓸기(한 칸 = 높이의 8%), 오른쪽 버튼·Esc·BrowserBack → 뒤로, 가운데 버튼·Home·Meta 단독 → 홈, 4번 버튼·Alt+Tab → 최근 앱,
    Meta+N 알림, Meta+A 빠른 설정, Meta+L 잠금, PrintScreen 스크린샷, Ctrl+Alt+Del → 전원 메뉴.
  - 글자: 포커스된 입력 칸에 `ACTION_SET_TEXT`(커서 위치에 끼워 넣기, 비밀번호 칸은 붙여넣기), Enter(한 줄 칸이면 IME 동작),
    Backspace·Delete·화살표·Ctrl+A/C/X/V. 한글 조합은 클라이언트의 글자(text) 이벤트로 받는다.
  - 소리 크기·미디어 키는 `AudioManager`.
- 클립보드: 원격 → 폰은 바로 쓴다. 폰 → 원격은 안드로이드 10+ 가 백그라운드 읽기를 막으므로, 우리 앱이 앞에 있을 때 + 원격이 요청할 때 +
  복사 버튼(접근성 클릭 이벤트)을 눌렀을 때 투명 액티비티를 잠깐 띄워 읽는다.
- 접속 알림(배너 대신): "이 폰을 원격으로 보는 중 — 기기(사용자) [끊기]" (여럿이면 [모두 끊기]). 접속자 이름은 역방향 DNS(MagicDNS)로 푼다
  (폰에는 `tailscale whois` 가 없어 세션 목록 자체는 IP 로 나온다).
- 상태(`DesktopState`): 잠금 = `KeyguardManager.isKeyguardLocked`, 화면 꺼짐 = `screensaver`. 원격 입력이 오면 화면을 켠다
  (잠금 해제는 하지 않는다 — PIN 은 원격에서 사용자가 직접). 접속 중에는 부분 wake lock + 저지연 와이파이.
- 파일 관리자·채팅·원격 동작(features): 시작 위치 = 공용 저장소·문서·받은 파일 폴더(`GetUserDirs` 에 바로 답함, 앱이 읽을 수 있는 곳만 보임),
  휴지통·입력 차단·원격 재시작은 "지원 안 함"으로 바로 답하고, 화면 잠그기는 접근성 전역 동작. 시청자 채팅은 폰 알림(중요도 높음)으로 띄우고
  알림의 [답장](RemoteInput) → `ChatReply`.
- TailDesk 서버: 기본 서버(`taildesk_proto::server::DEFAULT_SERVER`)에 상시 연결해 기기로 등록한다 (`settings::server()`,
  안드로이드엔 설정 파일·환경 변수가 없어 기본값) → 폰이 LTE 에 있어도 서버 기기 목록에 보이고 서버 경유 시그널링·TURN 으로 접속된다.
  서버가 없거나 죽어 있어도 직접 접속은 그대로. 디버그 빌드만 `AgentActivity --es server <주소|""|default>` 로 바꿀 수 있다(시험용 — 테일넷·루프백 주소만 되므로 에뮬레이터는 `adb reverse` 로 127.0.0.1 을 쓴다).
- 서비스는 `specialUse` 포그라운드로 먼저 뜨고(부팅 직후에도 허용), 화면 공유 동의를 받으면 `mediaProjection` 유형을 더한다(안드로이드 14 규칙).
- 부팅 후 자동 시작(선택, 기본 꺼짐) · 앱 업데이트 뒤 다시 시작. 잠금 부팅(LOCKED_BOOT) 상태에서는 시작하지 않는다.
- 빌드: `crates/agent-android/build-android.sh` (NDK `aarch64-linux-android26-clang`, C++ 런타임 정적 링크, 16KB 정렬) 를 앱 Gradle 의
  `preBuild` 가 부른다. `TAILDESK_SKIP_RUST=1` 이면 이미 만든 .so 를 쓴다. arm64-v8a 만.
- 시험: `cargo test -p taildesk-agent-android` — 단위 시험(입력 변환·프레임 조립·큐) + `tests/fake_phone.rs`
  (가짜 폰이 MediaCodec 처럼 프레임을 넣고 op 를 받는 종단 시험: WebRTC 영상·입력·스크린샷·클립보드·끊기·포트 충돌).

## 클라이언트

- **웹 클라이언트 하나**를 모든 곳에서 쓴다. 에이전트가 `/` 로 내장 제공하고, 앱들은 같은 빌드를 감싼다.
- 대시보드: 테일넷 기기 목록(온라인·TailDesk 여부·OS), 각 PC 에 붙은 세션(누가, 어떤 앱, 언제부터) + 끊기.
- 뷰어: 영상, 마우스·키보드·휠, 커서 표시, 화면 선택, 보기 전용, 클립보드 주고받기, 파일 올리기,
  Ctrl+Alt+Del, 전체 화면, 키 매핑(맥 Cmd→Ctrl 옵션, 오른쪽 Cmd/CapsLock → 한/영), 품질, 세션 패널.
- 모바일: 트랙패드 모드(상대 이동)·직접 터치 모드, 두 손가락 스크롤·우클릭, 소프트 키보드, 특수키 줄.
- 네이티브 다리(`window.taildeskNative`, 선택): 피어 목록, 클립보드, (안드로이드) 이 폰 원격 상태 — `docs/PROTOCOL.md` 참고.
- 안드로이드 앱 대시보드 오른쪽 아래의 '이 폰 원격 · 꺼짐/켜짐/n명' 칩 → 네이티브 설정 화면(`AgentActivity`).

## AI / CLI

`taildesk` CLI 는 에이전트 HTTP API 만 쓴다 (직접 캡처 안 함) → ssh 세션(윈도우 세션 0)에서도 동작.

```
taildesk [--host hp-windows] shot [-o shot.png] [--scale 0.5] [--jpeg] [--display N]
taildesk click X Y | dclick X Y | rclick X Y | move X Y | drag X1 Y1 X2 Y2 | scroll [--at X Y] DY
taildesk type "텍스트" | key ctrl+c | key ctrl+alt+del
taildesk clip get | clip set "텍스트"
taildesk info | sessions | kick <id> | hosts
taildesk devices | history [--device 기기] [--limit N]      # TailDesk 서버 (--server, TAILDESK_SERVER)
```

`--host` 이름을 DNS 로 못 찾으면 TailDesk 서버의 기기 목록에서 IP(·에이전트 포트)를 찾는다.

## 보안 메모

- 비밀번호 없음은 **의도된 설계**: 테일넷에 들어올 수 있는 기기 = 내 기기. ACL 은 Tailscale 관리 화면에서.
- 테일넷 밖 주소는 소켓 단에서 거절. 윈도우 방화벽 규칙도 테일넷 대역으로 한정.
- 원격 PC 에는 항상 배너로 접속 사실이 보인다 (몰래 보기 불가).
