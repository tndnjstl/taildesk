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
  + 오디오 m-line 하나(sendonly, Opus PT 111 `opus/48000/2`, `minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1`, 20ms 프레임)
  + 데이터채널 (input·control·file, 새 에이전트는 fs 도 — 에이전트가 생성, 클라는 `ondatachannel` 로 받음).
  - 소리 트랙은 스트림 id 가 영상(`taildesk`)과 다른 `taildesk-audio` 다 (브라우저가 립싱크로 영상을 늦추지 않게).
    클라는 영상·소리 트랙을 각자 `new MediaStream([track])` 으로 나눠 붙이는 게 좋다.
  - 소리 RTP 는 클라가 control 로 `{"t":"audio","on":true}` 를 보내야 흐른다 (기본 꺼짐 — 아무도 안 들으면 캡처 안 함).
    m=audio 가 없는 offer = 소리를 모르는 예전 에이전트.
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
| `fs` | ordered, reliable | 양방향 — 원격 파일 관리자·클립보드 이미지 (텍스트 JSON + 바이너리). 에이전트가 `features` 에 `"fs"` 를 알릴 때만 |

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
| `{"t":"quality","maxBitrate":8000000,"maxFps":30,"scale":1.0,"auto":true}` | 적용된 품질. `auto` = 자동 화질(이때 maxBitrate·maxFps 는 **상한**) |
| `{"t":"audio","on":true,"available":true}` | 내 세션의 소리 켬 상태 (접속 직후 `on:false` + audio 요청 응답). `available:false` = 이 PC 는 소리를 못 보냄 |
| `{"t":"media", MediaStatus}` | 인코더·지금 목표 비트레이트/fps·손실·RTT·소리 상태 (접속 직후 + 목표가 바뀔 때, 목표가 그대로여도 손실·RTT 가 바뀌었으면 2초마다, 최대 초당 1번 정도) |
| `{"t":"viewOnly","on":true}` | 내 세션 보기 전용 상태 |
| `{"t":"notice","level":"info","text":"…"}` | 알림 |
| `{"t":"fileStatus","id":"…","ok":true,"path":"C:\\Users\\mira\\Downloads\\a.zip","received":123}` | 파일 결과 |
| `{"t":"pong","ts":123.4}` | ping 응답 (지연 측정) |
| `{"t":"features","list":["fs","chat","actions","clipImage"]}` | 이 에이전트가 지원하는 추가 기능 (control 이 열린 직후 한 번). 없으면 구 에이전트 → 클라는 기존 file 패널만 |
| `{"t":"chat","id":3,"from":"macbook(tndnjstl)","fromId":"s-…","text":"…","ts":1765…}` | 채팅. 모든 시청자에게 전달. `fromId:"local"` = 원격 PC 앞 사람의 답장. 접속 직후 최근 6시간 기록(최대 50개)도 보낸다 |
| `{"t":"clipImage","seq":1,"size":12345,"width":800,"height":600}` | 원격 클립보드에 이미지가 생김(텍스트 없이 이미지만). 받으려면 fs 채널 `clipImage{seq}` |
| `{"t":"inputBlocked","on":true,"by":"macbook(tndnjstl)"}` | 원격 PC 입력 차단 상태 (접속 직후에도 켜져 있으면 보냄). 조작 가능한 시청자가 모두 나가면 저절로 풀림 |

클라 → 에이전트 (`proto::ClientControl`):

| 메시지 | 뜻 |
|---|---|
| `{"t":"display","id":1}` | 송출 화면 바꾸기 (모든 시청자 공통) |
| `{"t":"clip","text":"…"}` | 원격 클립보드에 넣기 |
| `{"t":"kf"}` | 키프레임 요청 |
| `{"t":"quality","maxBitrate":4000000,"maxFps":30,"scale":0.75,"auto":false}` | 품질 (null 은 그대로). `auto` 생략 = 그대로, `true` = 자동 화질(값은 상한), `false` = 고정 |
| `{"t":"audio","on":true}` | 내 세션 소리 켬/끔. 한 명이라도 켜면 에이전트가 소리 캡처를 시작, 모두 끄면 멈춤 |
| `{"t":"kick","id":"s-…"}` | 세션 끊기 |
| `{"t":"viewOnly","on":true}` | 내 세션 보기 전용 |
| `{"t":"ping","ts":123.4}` | |
| `{"t":"chat","text":"…"}` | 채팅 보내기 (최대 2000자, 제어 문자 제거) |
| `{"t":"action","action":"lockScreen"\|"blockInput"\|"unblockInput"\|"restartAgent"}` | 원격 동작 (보기 전용 세션은 거절). 결과는 `notice`. 재시작이 받아들여지면 모두에게 경고 notice 뒤, 종료 때 `kicked` 대신 시그널링 `error` 로 끊어 클라가 저절로 다시 붙는다 |

### 2.3 file

1. 텍스트 `{"t":"begin","id":"f1","name":"a.zip","size":12345,"dir":"C:\\Users\\mira\\Desktop"}` (`dir` 생략 = 다운로드 폴더. 있으면 원격 파일 관리자의 현재 폴더 — 절대 경로, 폴더가 아니면 fileStatus 오류)
2. 바이너리 메시지 여러 개 (각 ≤ 60KiB = 61440 바이트 권장. 에이전트는 데이터채널을 detach 해서 메시지 하나 256KiB 까지 받으므로 64KiB 도 괜찮다 — 예전 webrtc-rs 기본 수신 버퍼 65535 바이트에서는 64KiB 메시지가 채널을 닫았다. 에이전트 SDP 에 `a=max-message-size` 가 없으므로 브라우저는 64KiB 까지만 보낸다). `bufferedAmount` 가 1MiB 넘으면 `bufferedamountlow` 기다리기.
3. 텍스트 `{"t":"end","id":"f1"}` (취소는 `{"t":"cancel","id":"f1"}`)
4. 결과는 control 의 `fileStatus`. 저장 위치 = `dir` 또는 원격 PC 콘솔 사용자의 다운로드 폴더(이름 겹치면 ` (1)`).

### 2.4 fs (원격 파일 관리자, `proto::fs`)

- 텍스트 = JSON 요청(`FsRequest`)/응답(`FsResponse`). 모든 요청에 클라가 정한 `id`(u32), 응답에 같은 `id`.
- 바이너리 = **4바이트 빅엔디언 id + 데이터** (전체 ≤ 60KiB, `FS_CHUNK` = 61440). 내려받기 데이터(에이전트→클라)와
  클립보드 이미지 올리기(클라→에이전트)에 쓴다.
- 경로는 원격 PC 의 절대 경로 문자열(윈도우 `C:\…`, 맥 `/…`). `.`/`..` 는 글자 그대로 정리하고, 상대 경로는 `invalid`.
- 보기 전용 세션은 `places`·`list`·`download`·`clipImage` 만. 바꾸는 요청엔 `error{code:"viewOnly"}`.

요청 (클라 → 에이전트):

| 메시지 | 뜻 |
|---|---|
| `{"t":"places","id":1}` | 빠른 위치·드라이브 |
| `{"t":"list","id":2,"path":"C:\\Users\\mira"}` | 폴더 목록 (최대 5만 개, 폴더 먼저 이름순) |
| `{"t":"mkdir","id":3,"dir":"…","name":"새 폴더"}` | 새 폴더 |
| `{"t":"rename","id":4,"path":"…","name":"새 이름.txt"}` | 이름 바꾸기 (같은 폴더 안) |
| `{"t":"delete","id":5,"paths":["…"],"trash":true}` | 삭제. `trash` = 원격 사용자 휴지통(실패하면 `trashUnavailable` → 클라가 영구 삭제를 다시 확인). 최상위·홈과 그 위·시스템 폴더는 `denied` |
| `{"t":"download","id":6,"paths":["…"],"zipName":"묶음.zip"}` | 내려받기. 파일 하나면 그대로, 폴더나 여러 개면 zip 스트리밍(STORE, 링크 폴더는 따라가지 않음). 세션마다 하나씩 차례로 |
| `{"t":"ack","id":6,"received":1048576}` | 받은 바이트 (내려받기 흐름 제어). 에이전트는 `received + 8MiB`(`FS_WINDOW`) 넘게 앞서 보내지 않는다 → 클라는 1MiB 마다 ack |
| `{"t":"cancel","id":6}` | 내려받기·이미지 올리기 취소 → `error{code:"canceled"}` |
| `{"t":"clipImage","id":7,"seq":1}` | 원격 클립보드 이미지 받기 (control `clipImage` 의 seq. 바뀌었으면 `notFound`) — 내려받기와 같은 흐름 |
| `{"t":"putClipImage","id":8,"size":12345}` | 원격 클립보드에 PNG 넣기. 뒤이어 바이너리(id 8) 로 PNG 를 size 만큼 → `ok`. 최대 20MB |

응답 (에이전트 → 클라):

| 메시지 | 뜻 |
|---|---|
| `{"t":"places","id":1,"sep":"\\","home":"C:\\Users\\mira","user":"mira","places":[FsPlace],"roots":[FsPlace]}` | FsPlace = `{"name":"문서","path":"…","kind":"home"\|"desktop"\|"documents"\|"downloads"\|"drive"\|"volume"\|"root"}`. 홈은 **원격 PC 콘솔 사용자**의 것(윈도우 서비스는 SYSTEM 이라 따로 물어 본다) |
| `{"t":"list","id":2,"path":"…","parent":"…","entries":[FsEntry],"done":true,"truncated":true}` | 크면 여러 조각(`done:false` … `done:true`). FsEntry = `{"name":"a.txt","dir":false,"size":123,"mtime":1765…(ms),"link":true,"hidden":true}` (link·hidden 은 참일 때만) |
| `{"t":"ok","id":3,"path":"…","message":"…"}` | 성공 (`path` = 만든·바뀐 경로) |
| `{"t":"error","id":3,"message":"…","code":"notFound"\|"exists"\|"denied"\|"trashUnavailable"\|"canceled"\|"viewOnly"\|"invalid"}` | 실패 (code 없을 수 있음) |
| `{"t":"dlBegin","id":6,"name":"a.txt","size":123,"total":123,"zip":false,"files":1,"mime":"image/png"}` | 내려받기 시작. zip 이면 `size` 없음(`total` = 원본 합계, 진행률용) |
| `{"t":"dlEnd","id":6,"size":123,"skipped":["…"]}` | 끝. `skipped` = 읽지 못해 건너뛴 항목(zip 안에 `TailDesk-건너뛴-항목.txt` 로도 남김) |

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
 "state":{…},"sessions":[…],"media":{MediaStatus}}   // media 는 예전 에이전트엔 없음
```

- **자동 화질 (ABR)**: 에이전트가 각 시청자의 RTCP 수신 보고(RR: 손실률·지터, LSR/DLSR 로 RTT)를 읽어 1초마다
  **가장 나쁜 시청자** 기준으로 공통 목표를 정한다 (인코딩은 1번 → 모든 시청자에 팬아웃). 손실 > 5% → 20% 낮춤,
  손실 < 1% 가 5초 이어지면 → 10% 올림(상한 = 고른 품질), RTT 가 평소보다 250ms 넘게 늘면 올리지 않음·500ms 넘으면 10% 낮춤.
  목표가 상한의 절반 아래면 fps 도 비율만큼 낮춘다(최소 10). 소프트웨어 인코더(openh264)면 자동일 때 fps 상한 30.
  비트레이트·fps 변경은 키프레임을 만들지 않는다 (해상도 `scale` 이 바뀔 때만).

```jsonc
// MediaStatus (control 의 media, /api/info 의 media)
{"videoEncoder":"VideoToolbox H.264 (저지연)"|"NVIDIA H.264 Encoder MFT"|"openh264","hardware":true,
 "targetBitrate":6400000,"targetFps":30,"auto":true,"loss":0.02,"rttMs":12,
 "audio":true,"audioOn":true,"audioSource":"ScreenCaptureKit 시스템 소리"|"WASAPI 루프백 …"}
```

## 4. HTTP API

| 메서드 · 경로 | 요청 | 응답 |
|---|---|---|
| `GET /api/info` | | HostInfo (+ `media`: MediaStatus — 인코더·자동 화질 목표·소리) |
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
  /** (안드로이드 앱만) 이 폰을 원격으로 열어 주는 에이전트 */
  agent?: {
    /** { enabled, available, running, listening, port, error, sessions: SessionInfo[], streaming, frames, … } */
    status(): Promise<Record<string, unknown>>;
    /** 네이티브 설정 화면 열기 */
    open(): Promise<void>;
  };
  /** (안드로이드 앱만) 휴대폰 '다운로드' 폴더에 흘려 쓰기. 파일을 만들지 못하면 예외 */
  saveStream?(name: string, mime: string): {
    write(data: Uint8Array | Blob): Promise<void>;
    close(name?: string): Promise<string>;   // 결과 = 실제 저장된 이름 (같은 이름이 있으면 "이름 (1).확장자")
    abort(): Promise<void>;                  // 쓰던 파일 지우기
  };
  /** (안드로이드 앱만) Blob 하나 저장 */
  saveBlob?(blob: Blob, name: string): Promise<string>;
  /** (안드로이드 앱만) 소프트 키보드. 웹이 숨은 입력칸에 focus() 한 직후 show() 를 부르면 확실히 뜬다 */
  keyboard?: { show(): Promise<void>; hide(): Promise<void> };
}
```

- 안드로이드(WebView)는 `addJavascriptInterface` 로 동기 메서드를 노출하므로, 앱이 위 Promise 모양으로 감싸는 JS 를 주입한다.
- 안드로이드 WebView 는 `blob:` 다운로드(`<a download>`)를 스스로 저장하지 못한다. 그래서 앱이 `saveStream`/`saveBlob` 을 주고
  (Blob 을 1MB 조각 base64 로 넘겨 MediaStore.Downloads 에 바로 씀 → 큰 파일도 메모리에 모으지 않음, 끝나면 "다운로드 폴더에 저장됨" 토스트),
  `<a download href="blob:|data:">` 클릭과 DownloadListener 도 가로채 같은 길로 저장한다. 웹 클라이언트는 `viewer/save.ts` 에서 다리가 있으면 쓴다.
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
