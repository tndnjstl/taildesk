# TailDesk 통신 규약 (v1)

정본은 Rust 타입 `crates/proto/src/*.rs`. 이 문서는 웹 클라이언트·앱 개발용 요약.
JSON 필드는 camelCase, 메시지 종류는 `"t"`.

## 0. 주소

- 에이전트: `http://<호스트>:47800` (호스트 = MagicDNS 이름 `hp-windows` 또는 테일넷 IP `100.x.y.z`)
- 테일넷 주소·루프백이 아니면 거절. 모든 HTTP 응답에 `Access-Control-Allow-Origin: *`
  (+ `Access-Control-Allow-Methods: GET, POST, DELETE, OPTIONS`, `Access-Control-Allow-Headers: content-type`).

## 1. 시그널링 — `GET /ws` (WebSocket, 텍스트 JSON)

```
클라 → {"t":"hello","client":{"name":"맥북","platform":"macos","app":"web"},"viewOnly":false,"version":1}
에이전트 → {"t":"welcome","sessionId":"s-…","host":{HostInfo},"you":{SessionInfo}}
에이전트 → {"t":"offer","sdp":"v=0…"}
클라 → {"t":"answer","sdp":"v=0…"}
양쪽 → {"t":"ice","candidate":{"candidate":"candidate:…","sdpMid":"0","sdpMLineIndex":0,"usernameFragment":"…"}}
클라 → {"t":"bye"}                       (정상 종료)
에이전트 → {"t":"kicked","reason":"맥북(tndnjstl@) 님이 연결을 끊었습니다"}  후 소켓 닫음
에이전트 → {"t":"error","message":"…"}
```

- **에이전트가 offer** 를 만든다: 비디오 m-line 하나(sendonly, H.264 `packetization-mode=1;profile-level-id=42e01f;level-asymmetry-allowed=1`)
  + 데이터채널 3개 (에이전트가 생성, 클라는 `ondatachannel` 로 받음).
- 클라는 STUN/TURN 없이 `new RTCPeerConnection({iceServers: []})` 로도 된다. TailDesk 서버가 있으면 그 `/api/ice` 의
  TURN 을 넣을 수 있다 (6장 — 직접 UDP 가 안 될 때 TURN 릴레이로).
- trickle ICE. 에이전트는 테일넷 주소 후보(+ 서버에 붙어 있으면 TURN relay 후보)만 보낸다.
- WebSocket 이 끊기면 세션 종료. 클라는 끊기면 3초 뒤 재접속 시도(단, `kicked` 받았으면 재접속 안 함).

## 2. 데이터채널

| 이름 | 설정 | 방향 |
|---|---|---|
| `input` | ordered, reliable | 클라 → 에이전트 |
| `control` | ordered, reliable | 양방향 |
| `file` | ordered, reliable | 클라 → 에이전트 (텍스트 JSON + 바이너리) |

### 2.1 input (`proto::InputEvent`)

| 메시지 | 뜻 |
|---|---|
| `{"t":"mm","x":0.5,"y":0.5}` | 마우스 이동. **현재 화면 기준 0~1** |
| `{"t":"md","b":0}` / `{"t":"mu","b":0}` | 버튼 누름/뗌. b = W3C `MouseEvent.button` (0 왼쪽, 1 가운데, 2 오른쪽, 3 뒤로, 4 앞으로) |
| `{"t":"wh","dx":0,"dy":120}` | 휠. 120 = 한 칸. dy 양수 = 아래로(브라우저 deltaY 방향). 픽셀 단위 휠은 `px * 1.2` 정도로 환산 |
| `{"t":"kd","c":"KeyA"}` / `{"t":"ku","c":"KeyA"}` | 키. c = W3C `KeyboardEvent.code`. 한/영 = `Lang1`, 한자 = `Lang2` |
| `{"t":"txt","s":"안녕"}` | 유니코드 문자열 입력 (IME 조합 결과, 모바일 키보드, 붙여넣기 타이핑) |
| `{"t":"sas"}` | Ctrl+Alt+Del |
| `{"t":"rel"}` | 눌린 키·버튼 모두 떼기 (창이 포커스 잃을 때 클라가 보냄) |

키 처리 권장: 데스크톱 브라우저는 `keydown/keyup` 의 `code` 를 그대로 보냄 (조합 중 `isComposing`/`keyCode 229` 는 무시하고
`compositionend` 의 문자열을 `txt` 로). 모바일 소프트 키보드는 `input` 이벤트 문자열을 `txt` 로, Enter/Backspace 등은 kd/ku.

### 2.2 control

에이전트 → 클라 (`proto::AgentControl`):

| 메시지 | 뜻 |
|---|---|
| `{"t":"displays","list":[DisplayInfo],"current":0}` | 화면 목록 (접속 직후 + 바뀔 때) |
| `{"t":"cursor","id":"…","png":"<base64>","hx":3,"hy":3,"w":32,"h":32}` | 새 커서 모양 (처음 보는 id) |
| `{"t":"cursorId","id":"…"}` | 이미 받은 모양으로 바뀜 |
| `{"t":"cpos","x":0.5,"y":0.5,"vis":true}` | 원격 커서 위치 (0~1) |
| `{"t":"clip","text":"…"}` | 원격 클립보드 텍스트 바뀜. control 이 열린 직후에도 지금 클립보드를 한 번 보낸다(60KiB 이하일 때). 메시지 하나는 64KiB 를 넘을 수 없어 더 긴 클립보드는 오지 않는다 |
| `{"t":"sessions","list":[SessionInfo],"selfId":"s-…"}` | 이 PC 의 모든 세션 (접속 직후 + 바뀔 때) |
| `{"t":"state","state":DesktopState}` | 로그인 화면/잠금/사용자 전환 등 |
| `{"t":"quality","maxBitrate":8000000,"maxFps":30,"scale":1.0}` | 적용된 품질 |
| `{"t":"viewOnly","on":true}` | 내 세션 보기 전용 상태 |
| `{"t":"notice","level":"info","text":"…"}` | 알림 |
| `{"t":"fileStatus","id":"…","ok":true,"path":"C:\\Users\\mira\\Downloads\\a.zip","received":123}` | 파일 결과 |
| `{"t":"pong","ts":123.4}` | ping 응답 (지연 측정) |

클라 → 에이전트 (`proto::ClientControl`):

| 메시지 | 뜻 |
|---|---|
| `{"t":"display","id":1}` | 송출 화면 바꾸기 (모든 시청자 공통) |
| `{"t":"clip","text":"…"}` | 원격 클립보드에 넣기 |
| `{"t":"kf"}` | 키프레임 요청 |
| `{"t":"quality","maxBitrate":4000000,"maxFps":30,"scale":0.75}` | 품질 (null 은 그대로) |
| `{"t":"kick","id":"s-…"}` | 세션 끊기 |
| `{"t":"viewOnly","on":true}` | 내 세션 보기 전용 |
| `{"t":"ping","ts":123.4}` | |

### 2.3 file

1. 텍스트 `{"t":"begin","id":"f1","name":"a.zip","size":12345}`
2. 바이너리 메시지 여러 개 (각 ≤ 60KiB = 61440 바이트 권장. 에이전트는 데이터채널을 detach 해서 메시지 하나 256KiB 까지 받으므로 64KiB 도 괜찮다 — 예전 webrtc-rs 기본 수신 버퍼 65535 바이트에서는 64KiB 메시지가 채널을 닫았다. 에이전트 SDP 에 `a=max-message-size` 가 없으므로 브라우저는 64KiB 까지만 보낸다). `bufferedAmount` 가 1MiB 넘으면 `bufferedamountlow` 기다리기.
3. 텍스트 `{"t":"end","id":"f1"}` (취소는 `{"t":"cancel","id":"f1"}`)
4. 결과는 control 의 `fileStatus`. 저장 위치 = 원격 PC 콘솔 사용자의 다운로드 폴더(이름 겹치면 ` (1)`).

## 3. 공통 객체

```jsonc
// DisplayInfo — 물리 픽셀, 가상 데스크톱 좌표
{"id":0,"name":"\\\\.\\DISPLAY1","x":0,"y":0,"width":1920,"height":1080,"scale":1.0,"primary":true}
// SessionInfo
{"id":"s-…","kind":"viewer"|"ai","device":"macbook-pro","user":"tndnjstl@github","addr":"100.127.226.94",
 "client":{"name":"…","platform":"macos","app":"web"},"viewOnly":false,"since":1765600000000,"lastActive":1765600000000}
// DesktopState
{"desktop":"default"|"winlogon"|"screensaver"|"login"|"unknown","sessionId":1,"user":"mira","locked":false,"capturing":true,
 "problems":["화면 기록 권한 없음"]}   // problems: 한국어 문제 문구 목록, 없으면 [] (생략 가능)
// HostInfo (/api/info, welcome.host)
{"name":"hp-windows","hostname":"DESKTOP-JOSC2C7","os":"windows","osVersion":"…","version":"0.1.0","protocol":1,
 "tailscaleIps":["100.126.63.121"],"dnsName":"hp-windows.tail….ts.net","displays":[…],"currentDisplay":0,
 "state":{…},"sessions":[…]}
```

## 4. HTTP API

| 메서드 · 경로 | 요청 | 응답 |
|---|---|---|
| `GET /api/info` | | HostInfo |
| `GET /api/sessions` | | `[SessionInfo]` |
| `DELETE /api/sessions/{id}` | | `{"ok":true}` (AI 세션이면 그 주소 10분 차단) |
| `GET /api/peers` | | `{"peers":[PeerInfo]}` — tailscale status + 온라인 기기마다 `/api/info` (짧은 타임아웃) |
| `GET /api/screenshot?display=0&scale=0.5&format=png\|jpeg&quality=80` | | 이미지. 헤더 `X-TailDesk-Width/Height`(원본), `X-TailDesk-Image-Width/Height`, `X-TailDesk-Display`, `X-TailDesk-Scale` |
| `POST /api/input` | `{"display":0,"scale":0.5,"actions":[Action…]}` | `{"ok":true}` |
| `GET /api/clipboard` | | `{"text":"…"}` |
| `POST /api/clipboard` | `{"text":"…"}` | `{"ok":true}` |
| `GET /` (그 외 경로) | | 내장 웹 클라이언트 (SPA, 없는 경로는 index.html) |

PeerInfo: `{"name":"hp-windows","dnsName":"…","ip":"100.126.63.121","os":"windows","online":true,"isSelf":false,"taildesk":HostInfo|없음}`

Action (`"type"` 으로 구분, 좌표 = 원본 화면 픽셀, `scale` 을 주면 그 배율 스크린샷 기준):

```jsonc
{"type":"move","x":100,"y":200}
{"type":"click","x":100,"y":200,"button":"left"|"right"|"middle","count":1}   // x,y 생략 = 현재 위치
{"type":"down","button":"left"} {"type":"up","button":"left"}
{"type":"scroll","x":500,"y":500,"dy":3}           // 칸 단위, 양수 = 아래
{"type":"drag","fromX":10,"fromY":10,"toX":300,"toY":300}
{"type":"type","text":"안녕하세요"}
{"type":"key","combo":"ctrl+c"}                     // "ctrl+alt+del" 은 SAS, "win+r", "alt+f4", "hangul" …
{"type":"keyDown","key":"shift"} {"type":"keyUp","key":"shift"}
{"type":"wait","ms":300}
```

키 이름 규칙은 `proto::keys::code_for` / `parse_combo`.

오류: 4xx/5xx + `{"error":"…"}`. 테일넷 밖 주소는 403.

## 5. 네이티브 다리 (앱 안의 웹 클라이언트, 선택)

앱(WebView)이 `window.taildeskNative` 를 넣어주면 웹 클라이언트가 쓴다. 없으면 웹만으로 동작.

```ts
interface TaildeskNative {
  platform: "macos" | "windows" | "android";
  app: "mac-app" | "win-app" | "android-app";
  /** tailscale status 결과 (기기 목록). 못 하면 null → 웹 클라이언트가 알려진 에이전트의 /api/peers 사용 */
  peers(): Promise<{ name: string; dnsName: string; ip: string; os: string; online: boolean; isSelf: boolean }[] | null>;
  clipboardRead(): Promise<string>;
  clipboardWrite(text: string): Promise<void>;
  /** 기본 호스트 목록 (안드로이드 등 tailscale CLI 가 없는 곳) */
  seedHosts?(): Promise<string[]>;
}
```

- 안드로이드(WebView)는 `addJavascriptInterface` 로 동기 메서드를 노출하므로, 앱이 위 Promise 모양으로 감싸는 JS 를 주입한다.
- 윈도우 앱(`C:\Program Files\TailDesk\Client\TailDesk.exe`)은 웹 클라이언트를 `http://127.0.0.1:47880`(쓰는 중이면 47881~47889, 그다음 빈 포트)
  에서 서빙하고 같은 출처의 `GET /api/peers`(로컬 tailscale + 각 기기 /api/info)를 제공한다.
  다리도 주입한다: `app: "win-app"`, `peers()` = `null`(→ 같은 출처 `/api/peers` 사용), 클립보드 = 로컬 서버 `/__taildesk/clipboard`
  (Win32 클립보드 직접, 다른 출처 요청 거부). 창마다 생존 신호(SSE)를 세어 창이 모두 닫히면 약 8초 뒤 종료.
  → 웹 클라이언트는 다리의 `peers()` 가 null 이면 **같은 출처 `/api/peers`** 를 먼저 시도한다.
- 맥 앱(`/Applications/TailDesk.app`)은 WKWebView + `WKScriptMessageHandlerWithReply` 로 다리 전체(peers = 로컬 `tailscale status --json`)를 제공한다.

웹 클라이언트의 호스트 찾기 순서: ⓪ TailDesk 서버 `/api/devices` (6장) ① `taildeskNative.peers()` ② 같은 출처 `/api/peers`
③ 저장된 호스트들의 `/api/peers` ④ `taildeskNative.seedHosts()` / 설정에서 직접 입력한 호스트.

## 6. TailDesk 서버 (랑데부·릴레이, 선택)

RustDesk 의 hbbs(랑데부)+hbbr(릴레이) 역할. han-ubuntu 에서 docker 로 돈다 (`crates/server`, `deploy/server`).
**없어도 된다** — 에이전트·클라이언트는 서버가 꺼져 있으면 1~5장의 직접 접속만 쓴다. 정본 타입은 `crates/proto/src/server.rs`.

- 주소: `http://100.115.34.104:47900` (= `han-ubuntu:47900`). 테일넷 주소·루프백에만 바인드, 요청마다 원격 주소 확인(아니면 403).
- 포트: 47900/tcp (HTTP·WebSocket), 3478/udp+tcp (TURN), 49160-49200/udp (TURN 릴레이).

### 6.1 HTTP API (모든 응답 CORS `*`)

| 메서드 · 경로 | 응답 |
|---|---|
| `GET /api/info` | ServerInfo `{"kind":"taildesk-server","name":"han-ubuntu","version":"0.1.0","protocol":1,"tailscaleIps":[…],"dnsName":"…","started":ms,"agents":2,"turn":true}` — `kind` 로 에이전트와 구분 |
| `GET /api/devices` | `{"server":ServerInfo,"devices":[DeviceInfo]}` — 서버의 `tailscale status` 기기 + 서버에 붙은 에이전트 + 예전 에이전트(서버 미지원, `:47800/api/info` 로 확인) |
| `GET /api/history?limit=200&device=기기` | `{"entries":[HistoryEntry],"total":N}` 최근 것부터 (`device` = 기기 id 또는 이름) |
| `GET /api/ice` | `{"iceServers":[{"urls":["turn:100.115.34.104:3478?transport=udp","turn:…?transport=tcp"],"username":"만료유닉스초","credential":"…"}],"ttl":259200,"expires":ms}` |
| `DELETE /api/devices/{기기}/sessions/{세션}` | `{"ok":true}` — 서버에 붙은 에이전트면 연결로, 아니면 에이전트 API 를 직접 부름 |
| `GET /api/peers` | 4장과 같은 모양 (예전 클라이언트가 서버 주소를 '저장한 호스트' 로 넣어도 목록이 보이게) |
| `GET /download/` · `/download/{파일}` | 설치 파일 목록(HTML)·받기. APK 는 `application/vnd.android.package-archive` |
| `GET /` | 내장 웹 클라이언트 (대시보드) |

DeviceInfo: `{"id":"100.126.63.121","name":"hp-windows","dnsName":"…","ip":"100.126.63.121","os":"windows","online":true,
"isServer":false,"isYou":false,"port":47800,"registered":true,"taildesk":HostInfo|없음,"lastSeen":ms,"problems":["…"]}`
— `id` 는 테일넷 IP, 기본 포트(47800)가 아니면 `"IP:포트"` (웹 클라이언트의 호스트 키와 같은 모양). `registered` = 에이전트가 서버에 상시 연결 중(서버 경유 접속 가능).

HistoryEntry: `{"sessionId":"s-…","deviceId":"100.126.63.121","device":"hp-windows","kind":"viewer"|"ai","fromDevice":"macbook-pro",
"fromUser":"tndnjstl@","addr":"100.127.226.94","client":ClientInfo,"viewOnly":false,"relayed":true,"start":ms,"end":ms|없음,"active":false}`
— 서버가 `history.jsonl` 에 남긴다 (5000건 상한, 커지면 다시 씀). 에이전트가 끊긴 동안의 기록은 에이전트가 모아 뒀다 다시 붙으면 보낸다.

TURN 자격은 TURN REST 방식: username = 만료 시각(유닉스 초), credential = base64(HMAC-SHA1(서버 비밀키, username)), realm `taildesk`, 유효 3일.
비밀키는 서버 데이터 폴더 `turn-secret` (저장소에 없음). 테일넷·루프백이 아닌 상대로는 할당·중계하지 않는다.

### 6.2 서버 경유 시그널링 — `GET /ws/{기기}` (WebSocket)

`{기기}` = DeviceInfo 의 `id`, 또는 기기 이름·MagicDNS 이름·IP (`이름:포트` 도). 메시지는 **1장과 똑같다** (hello → welcome → offer …).
서버는 `tailscale whois` 로 접속자를 확인해 에이전트에 넘기고(세션의 device/user), 에이전트의 상시 연결로 메시지를 그대로 중계한다.
대상 에이전트가 서버에 없으면 `{"t":"error","message":"…"}` 후 닫음. 영상·데이터채널은 여전히 WebRTC(직접 또는 TURN).

웹 클라이언트의 연결 순서(설정 '연결 방식' = 자동): 에이전트 `/ws` 로 먼저 → 3초 안에 `welcome` 이 없거나 협상 전에 끊기면 서버 `/ws/{기기}`.
ICE 서버는 서버의 `/api/ice` (서버가 없으면 빈 목록). 'TURN 릴레이 강제' 면 처음부터 서버 경유 + `iceTransportPolicy: "relay"`.

### 6.3 에이전트 ↔ 서버 — `GET /agent` (WebSocket, 에이전트가 붙음)

에이전트 설정 `server` (기본 `http://100.115.34.104:47900`; 환경 변수 `TAILDESK_SERVER` > 설정 파일 `config.json` 의 `"server"`;
빈 문자열이면 끔). 설정 파일: 윈도우 `%ProgramData%\TailDesk\config.json`, 맥 `~/Library/Application Support/TailDesk/config.json`.

```
에이전트 → {"t":"register","host":HostInfo,"port":47800,"version":"0.1.0","protocol":1}
서버 → {"t":"welcome","server":ServerInfo,"id":"100.126.63.121","ice":IceConfig}
에이전트 → {"t":"host","host":HostInfo}                 (바뀌면 + 30초마다 = 하트비트)
에이전트 → {"t":"sessionStart","session":SessionInfo} / {"t":"sessionEnd","session":SessionInfo,"at":ms}
서버 → {"t":"ice","ice":IceConfig}                       (6시간마다 새 자격)
서버 → {"t":"open","sid":"r-…","addr":"100.x","device":"macbook-pro","user":"tndnjstl@"}   (클라가 /ws/{기기} 로 붙음)
서버 → {"t":"sig","sid":"r-…","data":"<ClientSignal JSON>"}  /  에이전트 → {"t":"sig","sid":"r-…","data":"<AgentSignal JSON>"}
에이전트 → {"t":"ping","sid":"r-…"} → 서버 {"t":"pong","sid":"r-…"} (클라 연결이 살아 있으면)
양쪽 → {"t":"close","sid":"r-…"}                        (중계 세션 끝)
서버 → {"t":"kick","req":1,"id":"s-…","by":"macbook-pro(tndnjstl@)"} → 에이전트 {"t":"kickResult","req":1,"ok":true}
```

- 서버는 15초마다 WebSocket ping, 45초 동안 아무것도 안 오면 끊는다. 에이전트는 끊기면 1초→60초 지수 백오프로 다시 붙는다 (10초 넘게 붙어 있었으면 1초부터 — 서버 재시작 뒤 곧바로 복구).
- 에이전트는 서버에 붙어 있을 때만 TURN(UDP) 을 ICE 서버로 쓴다. 서버가 없어도 직접 접속(1장)은 그대로 된다.
