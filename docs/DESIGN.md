# TailDesk 설계

자기 테일넷(Tailscale) 안에서만 쓰는 원격 데스크톱. 크롬 원격 데스크톱(CRD)을 기준으로 삼되, CRD 의 불편함
("그 PC 에서 특정 윈도우 사용자 + 크롬 로그인 상태여야만 접속 가능")을 없앤다.

## 목표

- **누가 로그인해 있든** 접속: 윈도우에서 mira 가 로그인해 있어도, 로그인 화면이어도, 잠금 화면이어도 보인다.
- 비밀번호 없음: **테일넷 주소(100.64.0.0/10, fd7a:115c:a1e0::/48)와 루프백만** 받는다. 인증·암호화는 Tailscale 이 한다.
- **다중 접속**: 폰과 맥북이 동시에 같은 PC 를 보고 조작한다 (모두 조작 가능, 원하면 보기 전용).
- **누가 붙어 있는지 보이고, 끊을 수 있다**: 원격 PC 화면 배너, 클라이언트 대시보드, CLI 모두에서.
- **AI 가 ssh·CLI 로 화면을 보고 조작**: `taildesk shot`, `taildesk click 100 200` …
- 클라이언트: 맥 · 윈도우 · 안드로이드 (모두 같은 웹 클라이언트를 감싼 얇은 앱). 에이전트: 윈도우 · 맥.

## 전체 구조

```
 [클라이언트]                                   [에이전트 :47800]
 웹 클라이언트(TS) ─ WebSocket 시그널링 ───────▶  agent-core (Rust, 공통)
   ├ 맥 앱(WKWebView)      ◀──── WebRTC ────────    ├ HTTP API (AI/CLI/대시보드)
   ├ 윈도우 앱(Edge --app)   H.264 영상 + 데이터채널  ├ WebRTC 세션·팬아웃
   └ 안드로이드 앱(WebView)   (input/control/file)   └ DesktopLink ⇄ 플랫폼
 taildesk CLI ─ HTTP ─────────────────────────▶       ├ agent-win: 서비스 ⇄ (파이프) ⇄ 세션 헬퍼
                                                     └ agent-mac: 같은 프로세스 (ScreenCaptureKit)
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
| `crates/media` | BGRA 축소·I420/NV12 변환, H.264 인코더(openh264)·`VideoEncoder` 트레이트, Opus(소리), PNG/JPEG, 커서 PNG | 기반 + media |
| `third_party/opus` | libopus 1.5.2 공식 소스, `cc` 로 정적 빌드 (`taildesk-opus-sys`, DLL 없음) | media |
| `crates/agent-core` | 서버·게이트·whois·피어·WebRTC·세션·AI API·내장 클라이언트·가짜 데스크톱 | core |
| `crates/cli` | `taildesk` CLI | core |
| `crates/server` | TailDesk 서버 (랑데부·TURN·접속 기록·대시보드·설치 파일) + `deploy/server` (docker) | server |
| `crates/agent-win` | 윈도우 서비스 + 세션 헬퍼 + 설치 | windows |
| `crates/agent-mac` | 맥 에이전트 + .app 패키징 | mac |
| `client/` | 웹 클라이언트 (TypeScript + Vite) | client |
| `apps/client-mac` | 맥 클라이언트 앱 (Swift, WKWebView) | shells |
| `apps/client-win` | 윈도우 클라이언트 (Rust, 127.0.0.1 서빙 + Edge 앱 창) | shells |
| `apps/client-android` | 안드로이드 클라이언트 (Kotlin, WebView) | shells |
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

## 미디어: 소리·하드웨어 인코딩·자동 화질 (media)

- **원격 소리**: Opus 48kHz 스테레오, 20ms 프레임, 96 kbps(인밴드 FEC, 손실 5% 가정). 시청자마다 Opus sendonly 트랙
  (`TrackLocalStaticSample`, 스트림 id `taildesk-audio`). 플랫폼은 소리를 켠 시청자가 **한 명이라도 있을 때만**
  캡처한다 (`DesktopCommand::SetAudio{on}`) → `DesktopEvent::Audio{data,ts_us,samples}` → 코어가 소리를 켠 시청자 트랙에만 쓴다.
  - 맥: ScreenCaptureKit 별도 SCStream(`capturesAudio`, `excludesCurrentProcessAudio`, 48k 스테레오). 영상 스트림과 따로라
    화면 바꿈·설정 변경에도 끊기지 않는다. 권한은 화면 기록과 같다.
  - 윈도우: 헬퍼(콘솔 세션) 안에서 WASAPI 루프백(기본 렌더 장치, 공유 모드, `AUTOCONVERTPCM` 으로 48k float 스테레오).
    48k float 를 거절하는 드라이버면 장치 믹스 형식으로 열고 직접 변환(정수→float, 채널 맞춤, 표본율 변환).
    10ms 폴링, 기본 장치가 바뀌거나 오류가 나면 3초 안에 다시 연다.
  - 공통 `media::audio::AudioPacer`: 장치 PCM → 20ms Opus. 장치가 조용해 데이터를 안 주면(루프백은 무음 때 버퍼가 없음)
    벽시계에 맞춰 무음 패킷을 채우고, 장치 시계가 벽시계와 어긋나면 기준을 옮긴다.
  - 클라이언트: 소리 기본 켬, 툴바에 켬/끔·볼륨. 자동재생 정책은 '연결' 클릭(사용자 제스처) 때 `<audio>` 를 미리 play() 하고,
    막히면 다음 터치/클릭/키 한 번에 다시 시도.
- **하드웨어 인코딩** (`media::VideoEncoder` 트레이트: 이름·하드웨어 여부·`set_rate`·`request_keyframe`·`encode(Picture)`):
  - 맥: VideoToolbox H.264 — `EnableLowLatencyRateControl`(저지연 인코더, 안 되면 일반 하드웨어), RealTime,
    `AllowFrameReordering=false`(B 프레임 없음), Constrained Baseline, 요청 때만 IDR(ForceKeyFrame), AverageBitRate·DataRateLimits·
    ExpectedFrameRate 를 세션 재생성 없이 변경. SCK 의 NV12 IOSurface 픽셀 버퍼를 **복사 없이** 넣고 AVCC → Annex-B(+SPS/PPS).
  - 윈도우: Media Foundation H.264 인코더 MFT — 하드웨어 MFT 우선(NVENC 등), 비동기 MFT 이벤트 펌프, ICodecAPI 로 저지연·CBR·
    MeanBitRate·B 프레임 0·ForceKeyFrame, Baseline. 입력은 기존 GPU 경로(D3D11 비디오 프로세서 BGRA→NV12)의 NV12 를
    시스템 메모리로 읽어 넣는다(복사 없는 D3D 표면 입력은 아직 아님). fps 변경은 MFT 를 다시 만들지 않고 비트레이트를 보정해 흉내.
    출력은 Annex-B 로 정리(SPS/PPS 보장, AUD·filler 제거).
  - 세션 생성 실패·연속 인코딩 오류(윈도우는 30프레임 연속 무출력도)면 openh264 로 자동 폴백 — 같은 헬퍼 안에서는 다시 하드웨어로
    돌아가지 않는다. `TAILDESK_ENCODER=software` 로 강제 가능.
  - 실제 인코더는 로그와 `DesktopEvent::MediaInfo` → `/api/info` 의 `media.videoEncoder`·`hardware`.
- **자동 화질(ABR, `agent-core/src/abr.rs`)**: 시청자마다 RTCP RR(손실률·지터·LSR/DLSR→RTT, 시청자가 SR 을 받아야 LSR 이 채워짐)을 모아 1초마다 가장 나쁜 시청자 기준으로
  공통 목표(비트레이트·fps)를 정한다. 손실 > 5% → ×0.8(초당 최대 1번), 손실 < 1% 가 5초 → ×1.1(상한 = 사용자가 고른 품질),
  지연(RTT − 최근 30초 최소 RTT) > 250ms 또는 지터 > 50ms → 올리지 않음, > 500ms → ×0.9. 패킷이 적은 구간(정지 화면)의
  손실률은 믿지 않는다. 하한 200 kbps, 목표가 상한의 절반 아래면 fps 도 비율만큼(최소 10). 소프트웨어 인코더면 자동일 때 fps 상한 30.
  - 비트레이트·fps 변경은 키프레임 없이(openh264 도 `SetOption` 으로 실행 중 변경), 해상도(scale)가 바뀔 때만 키프레임.
  - 클라이언트 '자동' 프리셋 = `quality{auto:true}`(상한 12 Mbps·60fps), 통계 패널에 지금 목표·인코더·손실·RTT.
    `media` 는 목표가 바뀔 때 + 손실·RTT 가 바뀌었으면 2초마다 다시 보낸다.
  - 시험: `testclient --loss 0.15 --loss-start 3 --loss-secs 8` (받은 영상 RTP 를 interceptor 맨 앞에서 버려 RR 손실로 보이게, NACK 끔),
    `testclient --rtcp-delay-ms 150` (받은 SR 을 늦게 처리해 RTT 가 늘어 보이게), 종단 시험 `agent-core/tests/media.rs`.
  - 윈도우 개발용: `run --log <파일>`, `TAILDESK_DEV_MOTION=1`(합성 움직임 화면으로 인코더 부하 측정), `selftest --bench`(하드웨어 인코더 포함).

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
  - 인코딩: Media Foundation 하드웨어 H.264 MFT 우선, 안 되면 `taildesk-media::H264Encoder` → 압축된 프레임만 파이프로
  - 소리: WASAPI 루프백 → Opus → 파이프 (`SetAudio` 로 켤 때만)
  - 커서: `GetCursorInfo` + 모양 → `CursorShape`/`CursorPos`
  - 입력: `SendInput` (W3C code → VK/스캔코드), 텍스트는 `KEYEVENTF_UNICODE`, Ctrl+Alt+Del 은 서비스가 `SendSAS`
  - 클립보드: 감시 + 쓰기
  - 배너: 항상 위 작은 창, `SetWindowDisplayAffinity(WDA_EXCLUDEFROMCAPTURE)` 로 원격 화면엔 안 찍힘, 세션마다 끊기 버튼
- IPC: 이름있는 파이프 (SYSTEM 만 접근), `proto::ipc` 프레이밍(MessagePack).

## 맥 에이전트 (agent-mac)

- 사용자 LaunchAgent 로 로그인 시 시작. 서명된 `TailDesk Agent.app` (화면 기록·손쉬운 사용 권한 유지).
- 캡처 ScreenCaptureKit, 입력 CGEvent, 클립보드 NSPasteboard, 배너 NSPanel(공유에서 제외).
- 인코딩 VideoToolbox(하드웨어, 실패 시 openh264), 소리 ScreenCaptureKit 오디오 — 위 '미디어' 참고.
  `taildesk-agent enc-bench` 로 하드웨어/소프트웨어 CPU 비교, `stream-test --audio` 로 소리 패킷·레벨 확인.
- 로그인 화면 지원은 범위 밖(사용자 세션 에이전트).

## 클라이언트

- **웹 클라이언트 하나**를 모든 곳에서 쓴다. 에이전트가 `/` 로 내장 제공하고, 앱들은 같은 빌드를 감싼다.
- 대시보드: 테일넷 기기 목록(온라인·TailDesk 여부·OS), 각 PC 에 붙은 세션(누가, 어떤 앱, 언제부터) + 끊기.
- 뷰어: 영상, 마우스·키보드·휠, 커서 표시, 화면 선택, 보기 전용, 클립보드 주고받기, 파일 올리기,
  Ctrl+Alt+Del, 전체 화면, 키 매핑(맥 Cmd→Ctrl 옵션, 오른쪽 Cmd/CapsLock → 한/영), 품질, 세션 패널.
- 모바일: 트랙패드 모드(상대 이동)·직접 터치 모드, 두 손가락 스크롤·우클릭, 소프트 키보드, 특수키 줄.
- 네이티브 다리(`window.taildeskNative`, 선택): 피어 목록, 클립보드 — `docs/PROTOCOL.md` 참고.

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
