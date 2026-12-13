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
  | { t: 'quality'; maxBitrate: number; maxFps: number; scale: number }
  | { t: 'viewOnly'; on: boolean }
  | { t: 'notice'; level: 'info' | 'warn' | 'error' | string; text: string }
  | { t: 'fileStatus'; id: string; ok: boolean; path?: string; error?: string; received: number }
  | { t: 'pong'; ts: number };

export type ClientControl =
  | { t: 'display'; id: number }
  | { t: 'clip'; text: string }
  | { t: 'kf' }
  | { t: 'quality'; maxBitrate: number | null; maxFps: number | null; scale: number | null }
  | { t: 'kick'; id: string }
  | { t: 'viewOnly'; on: boolean }
  | { t: 'ping'; ts: number };

// ── 2.3 file ────────────────────────────────────────────────

export type FileControl =
  | { t: 'begin'; id: string; name: string; size: number }
  | { t: 'end'; id: string }
  | { t: 'cancel'; id: string };
