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
  | ({ t: 'media' } & MediaStatus)
  // ── 추가 기능 (구 에이전트는 보내지 않음) ──
  /** 지원하는 추가 기능: "fs" | "chat" | "actions" | "clipImage" */
  | { t: 'features'; list: string[] }
  /** 채팅. fromId = 보낸 세션 id, 원격 PC 앞의 사람이면 "local". 접속 직후 최근 기록도 이것으로 온다 */
  | { t: 'chat'; id: number; from: string; fromId: string; text: string; ts: number }
  /** 원격 클립보드가 이미지로 바뀜 → fs 채널 clipImage{seq} 로 가져온다 */
  | { t: 'clipImage'; seq: number; size: number; width: number; height: number }
  /** 원격 PC 물리 입력 차단 상태 */
  | { t: 'inputBlocked'; on: boolean; by?: string };

export type ActionKind = 'lockScreen' | 'blockInput' | 'unblockInput' | 'restartAgent';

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
  | { t: 'audio'; on: boolean }
  | { t: 'chat'; text: string }
  | { t: 'action'; action: ActionKind };

// ── 2.3 file ────────────────────────────────────────────────

export type FileControl =
  /** dir = 저장할 원격 폴더 (없으면 콘솔 사용자의 다운로드 폴더) */
  | { t: 'begin'; id: string; name: string; size: number; dir?: string }
  | { t: 'end'; id: string }
  | { t: 'cancel'; id: string };

// ── 2.4 fs (원격 파일 관리자·클립보드 이미지) ─────────────────

export const DC_FS = 'fs';
/** 바이너리 메시지 하나의 최대 크기 (머리 4바이트 포함) */
export const FS_CHUNK = 60 * 1024;
/** 받은 바이트를 알리는 간격 (에이전트 창은 8MiB) */
export const FS_ACK_EVERY = 1024 * 1024;

export type FsRequest =
  | { t: 'places'; id: number }
  | { t: 'list'; id: number; path: string }
  | { t: 'mkdir'; id: number; dir: string; name: string }
  | { t: 'rename'; id: number; path: string; name: string }
  | { t: 'delete'; id: number; paths: string[]; trash: boolean }
  | { t: 'download'; id: number; paths: string[]; zipName?: string }
  | { t: 'ack'; id: number; received: number }
  | { t: 'cancel'; id: number }
  | { t: 'clipImage'; id: number; seq: number }
  | { t: 'putClipImage'; id: number; size: number };

export interface FsPlace {
  name: string;
  path: string;
  /** "home" | "desktop" | "documents" | "downloads" | "drive" | "volume" | "root" */
  kind: string;
}

export interface FsEntry {
  name: string;
  dir: boolean;
  size: number;
  /** 유닉스 ms (모르면 0) */
  mtime: number;
  link?: boolean;
  hidden?: boolean;
}

export type FsErrorCode = '' | 'notFound' | 'exists' | 'denied' | 'trashUnavailable' | 'canceled' | 'viewOnly' | 'invalid';

export type FsResponse =
  | { t: 'places'; id: number; sep: string; home: string; user: string; places: FsPlace[]; roots: FsPlace[] }
  | { t: 'list'; id: number; path: string; parent?: string; entries: FsEntry[]; done: boolean; truncated?: boolean }
  | { t: 'ok'; id: number; path?: string; message?: string }
  | { t: 'error'; id: number; message: string; code?: FsErrorCode }
  | { t: 'dlBegin'; id: number; name: string; size?: number; total: number; zip: boolean; files: number; mime?: string }
  | { t: 'dlEnd'; id: number; size: number; skipped?: string[] };
