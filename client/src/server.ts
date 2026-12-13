// TailDesk 서버(taildesk-server, 랑데부·릴레이) — docs/PROTOCOL.md 6장.
//
// - 서버 찾기: 설정값(자동이면 같은 출처 → han-ubuntu:47900 → 100.115.34.104:47900)의 /api/info 가 kind="taildesk-server" 인 곳
// - 기기 목록(/api/devices), 접속 기록(/api/history), TURN 자격(/api/ice), 서버 경유 시그널링(ws://서버/ws/{기기})
// - 연결 방식 설정: 자동(직접 → 3초 안에 안 되면 서버 경유) / 직접만 / 서버 경유 / TURN 강제
import { h } from './dom';
import { sameOriginUsable } from './env';
import { fetchJson, HttpError, normHost, splitKey } from './hosts';
import type { ClientInfo, HostInfo, SessionKind } from './proto';

export const SERVER_PORT = 47900;
export const SERVER_KIND = 'taildesk-server';
/** 서버 주소를 '자동' 으로 둘 때 차례로 묻는 곳 */
export const DEFAULT_SERVERS = ['han-ubuntu:47900', '100.115.34.104:47900'];

// ── 규약 (crates/proto/src/server.rs) ───────────────────────

export interface ServerInfo {
  kind: string;
  name: string;
  version: string;
  protocol: number;
  tailscaleIps: string[];
  dnsName: string;
  started: number;
  agents: number;
  turn: boolean;
}

export interface IceServerJson {
  urls: string[];
  username?: string;
  credential?: string;
}

export interface IceConfig {
  iceServers: IceServerJson[];
  ttl: number;
  expires: number;
}

export interface DeviceInfo {
  /** 서버 경유 접속 id: 테일넷 IP, 기본 포트가 아니면 "IP:포트" (클라이언트 호스트 키와 같은 모양) */
  id: string;
  name: string;
  dnsName: string;
  ip: string;
  os: string;
  online: boolean;
  isServer: boolean;
  isYou: boolean;
  port: number;
  /** 에이전트가 서버에 상시 연결 중 (= 서버 경유 접속 가능) */
  registered: boolean;
  taildesk?: HostInfo | null;
  lastSeen: number;
  problems: string[];
}

export interface DevicesResponse {
  server: ServerInfo;
  devices: DeviceInfo[];
}

export interface HistoryEntry {
  sessionId: string;
  deviceId: string;
  device: string;
  kind: SessionKind;
  fromDevice: string;
  fromUser: string;
  addr: string;
  client: ClientInfo;
  viewOnly: boolean;
  relayed: boolean;
  start: number;
  end?: number;
  active: boolean;
}

export interface HistoryResponse {
  entries: HistoryEntry[];
  total: number;
}

// ── 설정 ────────────────────────────────────────────────────

/** auto = 직접 먼저, 3초 안에 안 되면 서버 경유 / direct = 직접만 / server = 처음부터 서버 경유 / turn = 서버 경유 + TURN 릴레이만 */
export type LinkMode = 'auto' | 'direct' | 'server' | 'turn';

interface ServerPrefs {
  /** 'auto' | 'off' | "호스트[:포트]" */
  addr: string;
  mode: LinkMode;
}

const LS_PREFS = 'taildesk.server';

function readPrefs(): ServerPrefs {
  let v: Partial<ServerPrefs> = {};
  try {
    v = JSON.parse(localStorage.getItem(LS_PREFS) || '{}') as Partial<ServerPrefs>;
  } catch {
    v = {};
  }
  const mode: LinkMode = v.mode === 'direct' || v.mode === 'server' || v.mode === 'turn' ? v.mode : 'auto';
  return { addr: typeof v.addr === 'string' && v.addr ? v.addr : 'auto', mode };
}

function writePrefs(p: ServerPrefs): void {
  try {
    localStorage.setItem(LS_PREFS, JSON.stringify(p));
  } catch {
    /* 저장 불가 */
  }
}

export function linkMode(): LinkMode {
  return readPrefs().mode;
}

/** 서버 주소 입력 → 저장 값 ('auto' | 'off' | 정규화한 "호스트:포트"). 잘못된 값이면 null */
export function normServerAddr(input: string): string | null {
  const s = input.trim();
  if (!s || /^(auto|자동)$/i.test(s)) return 'auto';
  if (/^(off|none|끔|없음)$/i.test(s)) return 'off';
  const key = normHost(s);
  if (!key) return null;
  const { host, port } = splitKey(key);
  // 포트를 안 적었으면 서버 기본 포트 (normHost 는 47800 을 기본으로 떼어 내므로 원문으로 판단)
  const hasPort = /:\d+\/?$/.test(s.replace(/^[a-z]+:\/\//i, '').replace(/[/?#].*$/, ''));
  return `${host}:${hasPort ? port : SERVER_PORT}`;
}

// ── 서버 찾기 ───────────────────────────────────────────────

export interface ServerState {
  /** "http://호스트:포트" (찾지 못하면 null) */
  base: string | null;
  info: ServerInfo | null;
  /** 사용자에게 보여 줄 문장 */
  error: string;
  /** 설정에서 끔 */
  off: boolean;
  checkedAt: number;
}

const OK_TTL = 60_000;
const FAIL_TTL = 15_000;

let state: ServerState | null = null;
let pending: Promise<ServerState> | null = null;

function baseOf(addr: string): string {
  const { host, port } = splitKey(addr);
  return `http://${host}:${port}`;
}

function candidates(): string[] {
  const p = readPrefs();
  if (p.addr === 'off') return [];
  const out: string[] = [];
  if (p.addr !== 'auto') out.push(baseOf(p.addr));
  else {
    // 대시보드를 서버가 직접 내준 경우 (http://han-ubuntu:47900/)
    if (sameOriginUsable() && location.protocol === 'http:') out.push(location.origin);
    for (const a of DEFAULT_SERVERS) out.push(baseOf(a));
  }
  return [...new Set(out)];
}

async function askInfo(base: string): Promise<ServerInfo> {
  const r = await fetchJson<ServerInfo>(`${base}/api/info`, { timeout: 2500 });
  if (!r || r.kind !== SERVER_KIND) throw new HttpError('TailDesk 서버가 아닙니다', 0);
  return r;
}

/** 쓸 수 있는 서버 (캐시: 찾으면 60초, 못 찾으면 15초). force = 캐시 무시 */
export async function findServer(force = false): Promise<ServerState> {
  const now = Date.now();
  if (!force && state && now - state.checkedAt < (state.base ? OK_TTL : FAIL_TTL)) return state;
  if (pending) return pending;
  pending = (async () => {
    const cands = candidates();
    if (!cands.length) return (state = { base: null, info: null, error: '설정에서 서버를 껐습니다', off: true, checkedAt: Date.now() });
    // 동시에 묻고, 앞 순서의 성공을 고른다
    const results = await Promise.allSettled(cands.map((b) => askInfo(b)));
    for (let i = 0; i < cands.length; i++) {
      const r = results[i];
      if (r.status === 'fulfilled') return (state = { base: cands[i], info: r.value, error: '', off: false, checkedAt: Date.now() });
    }
    const first = results.find((r): r is PromiseRejectedResult => r.status === 'rejected');
    const why = first ? (first.reason as Error)?.message || '연결할 수 없음' : '연결할 수 없음';
    return (state = { base: null, info: null, error: `TailDesk 서버에 연결할 수 없습니다 (${why})`, off: false, checkedAt: Date.now() });
  })().finally(() => {
    pending = null;
  });
  return pending;
}

/** 서버 정보가 바뀌었거나 연결이 끊긴 것 같을 때 */
export function forgetServer(): void {
  state = null;
  ice = null;
}

/** 캐시만 (기다리지 않음) */
export function serverState(): ServerState | null {
  return state;
}

export function serverLabel(s: ServerState | null): string {
  if (!s || !s.base) return '';
  const host = s.base.replace(/^https?:\/\//, '');
  return s.info?.name && !host.startsWith(s.info.name) ? `${s.info.name} (${host})` : host;
}

// ── API ─────────────────────────────────────────────────────

export async function serverDevices(): Promise<{ server: ServerState; devices: DeviceInfo[] } | null> {
  const s = await findServer();
  if (!s.base) return null;
  try {
    const r = await fetchJson<DevicesResponse>(`${s.base}/api/devices`, { timeout: 4000 });
    if (!r || !Array.isArray(r.devices)) return null;
    s.info = r.server || s.info;
    return { server: s, devices: r.devices };
  } catch {
    forgetServer();
    return null;
  }
}

export async function serverHistory(limit = 300, device?: string): Promise<{ server: ServerState; history: HistoryResponse }> {
  const s = await findServer();
  if (!s.base) throw new HttpError(s.error || 'TailDesk 서버가 없습니다', 0);
  const q = new URLSearchParams({ limit: String(limit) });
  if (device) q.set('device', device);
  const history = await fetchJson<HistoryResponse>(`${s.base}/api/history?${q}`, { timeout: 5000 });
  return { server: s, history };
}

/** 서버를 통해 세션 끊기 (에이전트에 직접 닿지 않을 때). 서버가 없으면 false */
export async function serverKick(key: string, sid: string): Promise<boolean> {
  const s = await findServer();
  if (!s.base) return false;
  await fetchJson(`${s.base}/api/devices/${encodeURIComponent(key)}/sessions/${encodeURIComponent(sid)}`, { method: 'DELETE', timeout: 7000 });
  return true;
}

let ice: { base: string; cfg: IceConfig } | null = null;

/** TURN 자격 (만료 1분 전까지 재사용). 서버·TURN 이 없으면 [] */
export async function iceServers(): Promise<RTCIceServer[]> {
  const s = await findServer();
  if (!s.base || s.info?.turn === false) return [];
  if (!ice || ice.base !== s.base || ice.cfg.expires - Date.now() < 60_000) {
    try {
      ice = { base: s.base, cfg: await fetchJson<IceConfig>(`${s.base}/api/ice`, { timeout: 3000 }) };
    } catch {
      return [];
    }
  }
  return ice.cfg.iceServers.map((x) => ({ urls: x.urls, username: x.username, credential: x.credential }));
}

/** 이미 받아 둔 TURN 자격 (기다리지 않음) */
export function cachedIceServers(): RTCIceServer[] {
  if (!ice || ice.cfg.expires - Date.now() < 60_000 || !state?.base || ice.base !== state.base) return [];
  return ice.cfg.iceServers.map((x) => ({ urls: x.urls, username: x.username, credential: x.credential }));
}

/** 서버 경유 시그널링 주소. 서버가 없으면 null */
export async function relayUrl(key: string): Promise<string | null> {
  const s = await findServer();
  if (!s.base) return null;
  return `${s.base.replace(/^http/, 'ws')}/ws/${encodeURIComponent(key)}`;
}

// ── 설정 패널 ───────────────────────────────────────────────

/** 설정 패널에 넣을 '서버' 묶음 */
export function serverSettingsRows(): HTMLElement[] {
  const p = readPrefs();
  const status = h('div.set-note');
  const showStatus = async (force: boolean) => {
    status.textContent = '서버 확인 중…';
    const s = await findServer(force);
    status.textContent = s.off
      ? '서버를 쓰지 않습니다 — 직접 접속만'
      : s.base
        ? `연결됨: ${serverLabel(s)} · v${s.info?.version || '?'} · 에이전트 ${s.info?.agents ?? 0}대 · TURN ${s.info?.turn ? '있음' : '없음'}`
        : s.error;
  };
  const input = h('input.input', {
    type: 'text',
    value: p.addr === 'auto' ? '' : p.addr === 'off' ? '끔' : p.addr,
    placeholder: `자동 (${DEFAULT_SERVERS.join(' → ')})`,
    autocomplete: 'off',
    autocapitalize: 'off',
    spellcheck: 'false',
    inputmode: 'url',
  }) as HTMLInputElement;
  const save = () => {
    const v = normServerAddr(input.value);
    if (v === null) {
      status.textContent = '주소 형식이 올바르지 않습니다 (예: han-ubuntu:47900, 100.115.34.104:47900, 끔)';
      return;
    }
    const cur = readPrefs();
    if (cur.addr !== v) {
      writePrefs({ ...cur, addr: v });
      forgetServer();
    }
    input.value = v === 'auto' ? '' : v === 'off' ? '끔' : v;
    void showStatus(true);
  };
  input.addEventListener('change', save);
  input.addEventListener('keydown', (e) => {
    if (e.key === 'Enter') {
      e.preventDefault();
      input.blur();
    }
  });
  const mode = h(
    'select.select',
    null,
    ...(
      [
        ['auto', '자동 (직접 → 서버 경유)'],
        ['direct', '직접만'],
        ['server', '서버 경유'],
        ['turn', 'TURN 릴레이 강제'],
      ] as [LinkMode, string][]
    ).map(([v, l]) => h('option', { value: v }, l)),
  ) as HTMLSelectElement;
  mode.value = p.mode;
  mode.addEventListener('change', () => writePrefs({ ...readPrefs(), mode: mode.value as LinkMode }));
  const row = (label: string, desc: string, control: HTMLElement) =>
    h('label.set-row', null, h('div.set-text', null, h('div.set-label', null, label), h('div.set-desc', null, desc)), control);
  void showStatus(false);
  return [
    h('div.set-group', null, 'TailDesk 서버'),
    row('서버 주소', "기기 목록·접속 기록·서버 경유 접속에 씁니다. 비우면 자동, '끔' 이면 쓰지 않습니다.", input),
    row(
      '연결 방식',
      '자동 = 원격 PC 에 직접 붙고, 3초 안에 안 되면 서버를 거쳐 붙습니다. TURN 강제는 영상까지 서버를 거칩니다 (시험용).',
      mode,
    ),
    status,
  ];
}

/** 대시보드에 보여 줄 서버 상태 한 줄 (캐시만 봄) */
export function serverStatusLine(): { text: string; level: 'ok' | 'bad' | 'muted' } {
  const s = state;
  if (!s) return { text: 'TailDesk 서버 확인 중…', level: 'muted' };
  if (s.off) return { text: 'TailDesk 서버 꺼 둠 — 직접 접속만', level: 'muted' };
  if (!s.base) return { text: 'TailDesk 서버에 연결할 수 없음 — 직접 접속만 됩니다', level: 'bad' };
  const i = s.info;
  const parts = [`TailDesk 서버 ${serverLabel(s)}`, `에이전트 ${i?.agents ?? 0}대 연결`, i?.turn ? 'TURN 릴레이 사용 가능' : 'TURN 없음'];
  return { text: parts.join(' · '), level: 'ok' };
}
