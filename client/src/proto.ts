// TailDesk 규약 v1 — 정본은 crates/proto/src/*.rs, 요약은 docs/PROTOCOL.md.
// JSON 은 camelCase, 메시지 종류는 "t".

export const PROTOCOL_VERSION = 1;
export const DEFAULT_PORT = 47800;
export const FILE_CHUNK = 64 * 1024;
export const WHEEL_NOTCH = 120;

export interface ClientInfo {
  name: string;
  /** "macos" | "windows" | "android" | "ios" | "linux" | "web" | "cli" */
  platform: string;
  /** "web" | "mac-app" | "win-app" | "android-app" | "cli" */
  app: string;
}

export interface DisplayInfo {
  id: number;
  name: string;
  x: number;
  y: number;
  width: number;
  height: number;
  scale: number;
  primary: boolean;
}

export interface DesktopState {
  /** "default" | "winlogon" | "screensaver" | "login" | "unknown" */
  desktop: string;
  sessionId: number;
  user: string;
  locked: boolean;
  capturing: boolean;
  /** 사용자에게 보여 줄 문제 (권한 없음, 캡처 실패 등). 없으면 빈 배열(구버전 에이전트는 필드 없음) */
  problems?: string[];
}

export type SessionKind = 'viewer' | 'ai';

export interface SessionInfo {
  id: string;
  kind: SessionKind;
  device: string;
  user: string;
  addr: string;
  client: ClientInfo;
  viewOnly: boolean;
  since: number;
  lastActive: number;
}

export interface HostInfo {
  name: string;
  hostname: string;
  os: string;
  osVersion: string;
  version: string;
  protocol: number;
  tailscaleIps: string[];
  dnsName: string;
  displays: DisplayInfo[];
  currentDisplay: number;
  state: DesktopState;
  sessions: SessionInfo[];
  /** (media) 인코더·소리·자동 화질 상태. 구버전 에이전트는 없음 */
  media?: MediaStatus;
}

/** (media) 인코딩·소리 상태: `/api/info` 의 media, control 의 `{"t":"media",…}` */
export interface MediaStatus {
  /** 영상 인코더 ("openh264" / "VideoToolbox" / MFT 이름). 모르면 빈 문자열 */
  videoEncoder: string;
  hardware: boolean;
  /** 지금 목표 비트레이트 (bps) — 자동 화질이면 네트워크에 맞춰 바뀜 */
  targetBitrate: number;
  targetFps: number;
  auto: boolean;
  /** 가장 나쁜 시청자의 최근 손실률 (0~1, RTCP 수신 보고) */
  loss: number;
  /** 가장 나쁜 시청자의 RTT (ms, RTCP). 모르면 0 */
  rttMs: number;
  /** 원격 소리를 보낼 수 있음 */
  audio: boolean;
  /** 지금 소리를 캡처·송출 중 (소리를 켠 시청자 있음) */
  audioOn: boolean;
  /** 소리 캡처 방식·상태 */
  audioSource: string;
}

export interface PeerInfo {
  name: string;
  dnsName: string;
  ip: string;
  os: string;
  online: boolean;
  isSelf: boolean;
  taildesk?: HostInfo | null;
}

export interface PeersResponse {
  peers: PeerInfo[];
}

export interface IceCandidateJson {
  candidate: string;
  sdpMid?: string | null;
  sdpMLineIndex?: number | null;
  usernameFragment?: string | null;
}

// ── 1. 시그널링 ─────────────────────────────────────────────

export type ClientSignal =
  | { t: 'hello'; client: ClientInfo; viewOnly: boolean; version: number }
  | { t: 'answer'; sdp: string }
  | { t: 'ice'; candidate: IceCandidateJson }
  | { t: 'bye' };

export type AgentSignal =
  | { t: 'welcome'; sessionId: string; host: HostInfo; you: SessionInfo }
  | { t: 'offer'; sdp: string }
  | { t: 'ice'; candidate: IceCandidateJson }
  | { t: 'kicked'; reason: string }
  | { t: 'error'; message: string };

// ── 2.1 input ───────────────────────────────────────────────

export type InputEvent =
  | { t: 'mm'; x: number; y: number }
  | { t: 'md'; b: number }
  | { t: 'mu'; b: number }
  | { t: 'wh'; dx: number; dy: number }
  | { t: 'kd'; c: string }
  | { t: 'ku'; c: string }
  | { t: 'txt'; s: string }
  | { t: 'sas' }
  | { t: 'rel' };

// ── 2.2 control ─────────────────────────────────────────────

export type AgentControl =
  | { t: 'displays'; list: DisplayInfo[]; current: number }
  | { t: 'cursor'; id: string; png: string; hx: number; hy: number; w: number; h: number }
  | { t: 'cursorId'; id: string }
  | { t: 'cpos'; x: number; y: number; vis: boolean }
  | { t: 'clip'; text: string }
  | { t: 'sessions'; list: SessionInfo[]; selfId: string }
  | { t: 'state'; state: DesktopState }
  /** auto = 자동 화질 켜짐 (구버전 에이전트는 없음). maxBitrate·maxFps 는 상한 */
  | { t: 'quality'; maxBitrate: number; maxFps: number; scale: number; auto?: boolean }
  | { t: 'viewOnly'; on: boolean }
  | { t: 'notice'; level: 'info' | 'warn' | 'error' | string; text: string }
  | { t: 'fileStatus'; id: string; ok: boolean; path?: string; error?: string; received: number }
  | { t: 'pong'; ts: number }
  /** (media) 내 세션의 소리 상태. available = 원격 PC 가 소리를 보낼 수 있음 */
  | { t: 'audio'; on: boolean; available: boolean }
  /** (media) 지금 인코딩 목표·인코더 (자동 화질이 바꿀 때마다) */
  | ({ t: 'media' } & MediaStatus);

export type ClientControl =
  | { t: 'display'; id: number }
  | { t: 'clip'; text: string }
  | { t: 'kf' }
  /** auto: 자동 화질 켜기/끄기 (없으면 그대로) */
  | { t: 'quality'; maxBitrate: number | null; maxFps: number | null; scale: number | null; auto?: boolean }
  | { t: 'kick'; id: string }
  | { t: 'viewOnly'; on: boolean }
  | { t: 'ping'; ts: number }
  /** (media) 내 세션 소리 받기 켜기/끄기 (에이전트 기본은 꺼짐 — 클라가 켠다) */
  | { t: 'audio'; on: boolean };

// ── 2.3 file ────────────────────────────────────────────────

export type FileControl =
  | { t: 'begin'; id: string; name: string; size: number }
  | { t: 'end'; id: string }
  | { t: 'cancel'; id: string };
