// 호스트 주소·저장·HTTP API·기기 찾기.
//
// 찾기 순서 (docs/PROTOCOL.md 5장·6장):
//  ⓪ TailDesk 서버의 /api/devices (server.ts)
//  ① taildeskNative.peers()  ② 같은 출처 /api/peers  ③ 저장된 호스트들의 /api/peers
//  ④ taildeskNative.seedHosts() / 직접 입력한 호스트
// 저장·시드 호스트는 피어 목록에 없으면 /api/info 로 따로 확인해 카드로 보여 준다.
import { native, sameOriginUsable } from './env';
import { DEFAULT_PORT, type HostInfo, type PeerInfo, type PeersResponse } from './proto';
import { serverDevices, serverKick, serverLabel, type DeviceInfo } from './server';

// ── 주소 ────────────────────────────────────────────────────

/**
 * 사용자가 입력한 주소 → 정규화된 키.
 * "hp-windows", "100.1.2.3", "127.0.0.1:47810", "[fd7a::1]:47800", "http://hp-windows:47800/" …
 * 기본 포트(47800)는 떼어 낸다. 잘못된 값이면 null.
 */
export function normHost(input: string): string | null {
  let s = input.trim();
  if (!s) return null;
  s = s.replace(/^[a-z][a-z0-9+.-]*:\/\//i, '').replace(/[/?#].*$/, '');
  if (!s) return null;
  let host: string;
  let port: number | null = null;
  if (s.startsWith('[')) {
    const m = /^\[([0-9a-f:.%]+)\](?::(\d+))?$/i.exec(s);
    if (!m) return null;
    host = `[${m[1].toLowerCase()}]`;
    port = m[2] ? Number(m[2]) : null;
  } else if ((s.match(/:/g) || []).length > 1) {
    if (!/^[0-9a-f:.]+$/i.test(s)) return null;
    host = `[${s.toLowerCase()}]`;
  } else {
    const m = /^([^:]+)(?::(\d+))?$/.exec(s);
    if (!m) return null;
    host = m[1].toLowerCase().replace(/\.$/, '');
    port = m[2] ? Number(m[2]) : null;
    if (!/^[a-z0-9_.-]+$/i.test(host)) return null;
  }
  if (port !== null && (!Number.isInteger(port) || port < 1 || port > 65535)) return null;
  return port && port !== DEFAULT_PORT ? `${host}:${port}` : host;
}

export function splitKey(key: string): { host: string; port: number } {
  const m = /^(\[[^\]]+\]|[^:]+)(?::(\d+))?$/.exec(key);
  if (!m) return { host: key, port: DEFAULT_PORT };
  return { host: m[1], port: m[2] ? Number(m[2]) : DEFAULT_PORT };
}

export function hostBase(key: string): string {
  const { host, port } = splitKey(key);
  return `http://${host}:${port}`;
}

export function wsUrl(key: string): string {
  const { host, port } = splitKey(key);
  return `ws://${host}:${port}/ws`;
}

// ── HTTP ────────────────────────────────────────────────────

export class HttpError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

export async function fetchJson<T>(
  url: string,
  opts: { method?: string; body?: unknown; timeout?: number } = {},
): Promise<T> {
  const ctl = new AbortController();
  const timer = setTimeout(() => ctl.abort(), opts.timeout ?? 4000);
  try {
    const res = await fetch(url, {
      method: opts.method || 'GET',
      signal: ctl.signal,
      cache: 'no-store',
      headers: opts.body !== undefined ? { 'content-type': 'application/json' } : undefined,
      body: opts.body !== undefined ? JSON.stringify(opts.body) : undefined,
    });
    const text = await res.text();
    let data: unknown = null;
    try {
      data = text ? JSON.parse(text) : null;
    } catch {
      throw new HttpError(res.ok ? 'TailDesk 응답이 아닙니다' : `HTTP ${res.status}`, res.status);
    }
    if (!res.ok) {
      const err = data && typeof data === 'object' && 'error' in data ? String((data as { error: unknown }).error) : '';
      const msg = err || `HTTP ${res.status}`;
      throw new HttpError(res.status === 403 ? `접근 거부(403): ${msg}` : msg, res.status);
    }
    return data as T;
  } catch (e) {
    if (e instanceof HttpError) throw e;
    if ((e as Error)?.name === 'AbortError') throw new HttpError('응답 시간 초과', 0);
    throw new HttpError('연결할 수 없음', 0);
  } finally {
    clearTimeout(timer);
  }
}

function looksLikeHost(x: unknown): x is HostInfo {
  return !!x && typeof x === 'object' && 'protocol' in x && 'sessions' in x && Array.isArray((x as HostInfo).sessions);
}

export const api = {
  async info(key: string, timeout = 2500): Promise<HostInfo> {
    const r = await fetchJson<unknown>(`${hostBase(key)}/api/info`, { timeout });
    if (!looksLikeHost(r)) throw new HttpError('TailDesk 에이전트가 아닙니다', 0);
    return r;
  },
  async peers(key: string, timeout = 3500): Promise<PeerInfo[]> {
    const r = await fetchJson<PeersResponse>(`${hostBase(key)}/api/peers`, { timeout });
    if (!r || !Array.isArray(r.peers)) throw new HttpError('피어 목록 형식이 아닙니다', 0);
    return r.peers;
  },
  async kick(key: string, id: string): Promise<void> {
    try {
      await fetchJson(`${hostBase(key)}/api/sessions/${encodeURIComponent(id)}`, { method: 'DELETE', timeout: 4000 });
    } catch (e) {
      // 에이전트에 직접 닿지 않으면 TailDesk 서버를 통해
      if (e instanceof HttpError && e.status === 0 && (await serverKick(key, id).catch(() => false))) return;
      throw e;
    }
  },
};

// ── 저장 ────────────────────────────────────────────────────

const LS_HOSTS = 'taildesk.hosts';
const LS_META = 'taildesk.hostMeta';

function readJson<T>(k: string, def: T): T {
  try {
    const v = localStorage.getItem(k);
    return v ? (JSON.parse(v) as T) : def;
  } catch {
    return def;
  }
}

function writeJson(k: string, v: unknown): void {
  try {
    localStorage.setItem(k, JSON.stringify(v));
  } catch {
    /* 저장 불가(사생활 모드 등) — 무시 */
  }
}

export function savedHosts(): string[] {
  const v = readJson<unknown>(LS_HOSTS, []);
  return Array.isArray(v) ? v.filter((x): x is string => typeof x === 'string') : [];
}

export function addSavedHost(key: string): void {
  const list = savedHosts().filter((k) => k !== key);
  list.push(key);
  writeJson(LS_HOSTS, list);
}

export function removeSavedHost(key: string): void {
  writeJson(
    LS_HOSTS,
    savedHosts().filter((k) => k !== key),
  );
}

interface HostMeta {
  name: string;
  os: string;
}

function rememberMeta(key: string, meta: HostMeta): void {
  const all = readJson<Record<string, HostMeta>>(LS_META, {});
  const prev = all[key];
  if (prev && prev.name === meta.name && prev.os === meta.os) return;
  all[key] = meta;
  writeJson(LS_META, all);
}

export function hostMeta(key: string): HostMeta | undefined {
  return readJson<Record<string, HostMeta>>(LS_META, {})[key];
}

// ── 찾기 ────────────────────────────────────────────────────

export type Reach = 'ok' | 'none' | 'unreachable' | 'unknown';

export interface HostEntry {
  /** 접속 주소 (정규화 키) */
  key: string;
  name: string;
  /** MagicDNS 이름 또는 IP */
  detail: string;
  /** windows | macos | linux | android | ios | other */
  os: string;
  /** null = 모름 (tailscale 정보 없음) */
  online: boolean | null;
  /** 이 클라이언트가 돌고 있는 기기 */
  thisDevice: boolean;
  saved: boolean;
  seed: boolean;
  info: HostInfo | null;
  /** TailDesk 에이전트 응답 여부 */
  reach: Reach;
  error?: string;
  aliases: string[];
  /** 에이전트가 TailDesk 서버에 연결돼 있음 (직접 안 되면 서버 경유 가능) */
  registered?: boolean;
}

export interface Discovery {
  hosts: HostEntry[];
  /** 기기 목록을 어디서 얻었나 */
  source: 'server' | 'native' | 'origin' | 'saved' | 'seed' | 'none';
  sourceLabel: string;
}

export function normOs(os: string | undefined): string {
  const o = (os || '').toLowerCase();
  if (o.startsWith('win')) return 'windows';
  if (o === 'macos' || o === 'darwin' || o.startsWith('mac')) return 'macos';
  if (o.includes('android')) return 'android';
  if (o === 'ios' || o.includes('iphone') || o.includes('ipad')) return 'ios';
  if (o.includes('linux') || o.includes('ubuntu') || o.includes('debian')) return 'linux';
  return 'other';
}

/** 에이전트가 없다고 확인된 주소를 잠시 기억 (5초마다 헛되이 두드리지 않게) */
const noAgentUntil = new Map<string, number>();

async function probe(key: string): Promise<{ info: HostInfo | null; reach: Reach; error?: string }> {
  const until = noAgentUntil.get(key);
  if (until && until > Date.now()) return { info: null, reach: 'none' };
  try {
    const info = await api.info(key, 1800);
    noAgentUntil.delete(key);
    return { info, reach: 'ok' };
  } catch (e) {
    noAgentUntil.set(key, Date.now() + 30_000);
    return { info: null, reach: 'none', error: (e as Error).message };
  }
}

function withTimeout<T>(p: Promise<T>, ms: number): Promise<T> {
  return new Promise((resolve, reject) => {
    const t = setTimeout(() => reject(new Error('시간 초과')), ms);
    p.then(
      (v) => {
        clearTimeout(t);
        resolve(v);
      },
      (e) => {
        clearTimeout(t);
        reject(e);
      },
    );
  });
}

function aliasesOf(p: PeerInfo): string[] {
  const out = [p.name, p.dnsName, p.dnsName?.split('.')[0], p.ip, ...(p.taildesk?.tailscaleIps || [])];
  if (p.taildesk) out.push(p.taildesk.name, p.taildesk.hostname, p.taildesk.dnsName);
  return out.filter((x): x is string => !!x).map((x) => x.toLowerCase().replace(/\.$/, ''));
}

/** 같은 출처가 에이전트인지 (에이전트가 / 로 클라이언트를 내장 제공하는 경우) */
async function originAgent(): Promise<{ key: string; info: HostInfo } | null> {
  if (!sameOriginUsable()) return null;
  const key = normHost(location.host);
  if (!key) return null;
  try {
    const r = await fetchJson<unknown>(`${location.origin}/api/info`, { timeout: 2500 });
    return looksLikeHost(r) ? { key, info: r } : null;
  } catch {
    return null;
  }
}

/** 서버 목록의 기기 → 카드 */
function serverEntry(d: DeviceInfo): HostEntry | null {
  const key = normHost(d.id);
  if (!key) return null;
  const t = d.taildesk;
  // 기본 포트가 아닌 에이전트(시험용 등)는 이름으로 저장 호스트와 짝짓지 않는다
  const names = splitKey(key).port === DEFAULT_PORT ? [d.name, d.dnsName, d.dnsName?.split('.')[0], d.ip, ...(t?.tailscaleIps || []), t?.name, t?.hostname, t?.dnsName] : [];
  return {
    key,
    name: t?.name || d.name || key,
    detail: key !== normHost(d.ip || '') ? [key, d.dnsName].filter(Boolean).join(' · ') : d.dnsName || d.ip || '',
    os: normOs(t?.os || d.os),
    online: !!d.online,
    thisDevice: !!d.isYou,
    saved: false,
    seed: false,
    info: t ?? null,
    reach: t ? 'ok' : 'none',
    error: d.problems?.length ? d.problems.join(' / ') : undefined,
    aliases: [...new Set([key, ...names.filter((x): x is string => !!x).map((x) => x.toLowerCase().replace(/\.$/, ''))])],
    registered: d.registered,
  };
}

export async function discover(): Promise<Discovery> {
  const nat = native();
  const saved = savedHosts();
  let seeds: string[] = [];
  if (nat?.seedHosts) {
    try {
      const s = await withTimeout(nat.seedHosts(), 3000);
      seeds = (Array.isArray(s) ? s : []).map((x) => normHost(String(x))).filter((x): x is string => !!x);
    } catch {
      /* 시드 없음 */
    }
  }

  let peers: PeerInfo[] | null = null;
  /** 목록을 준 에이전트의 주소 (isSelf 피어의 접속 주소로 씀). 네이티브·윈도우 앱이면 null */
  let providerKey: string | null = null;
  /** 목록 제공자가 각 기기의 /api/info 까지 확인해 줬나 (에이전트의 /api/peers 는 그렇다) */
  let trusted = false;
  let source: Discovery['source'] = 'none';

  // ⓪ TailDesk 서버
  const srv = await serverDevices();
  if (srv) {
    peers = [];
    source = 'server';
  }

  // ① 네이티브 다리
  if (!peers && nat && typeof nat.peers === 'function') {
    try {
      const p = await withTimeout(nat.peers(), 5000);
      if (Array.isArray(p)) {
        peers = p.map((x) => ({ ...x, taildesk: null }));
        source = 'native';
      }
    } catch {
      /* 다음 방법으로 */
    }
  }

  // ② 같은 출처
  const origin = await originAgent();
  if (!peers && sameOriginUsable()) {
    try {
      const r = await fetchJson<PeersResponse>(`${location.origin}/api/peers`, { timeout: 4000 });
      if (r && Array.isArray(r.peers)) {
        peers = r.peers;
        source = 'origin';
        providerKey = origin?.key ?? null;
        trusted = !!origin;
      }
    } catch {
      /* 다음 방법으로 */
    }
  }

  // ③ 저장된 호스트 → ④ 시드 호스트 (병렬로 묻고 순서대로 첫 성공)
  if (!peers) {
    const cands = [...new Set([...saved, ...seeds])];
    const results = await Promise.allSettled(cands.map((k) => api.peers(k)));
    for (let i = 0; i < cands.length; i++) {
      const r = results[i];
      if (r.status === 'fulfilled') {
        peers = r.value;
        providerKey = cands[i];
        trusted = true;
        source = saved.includes(cands[i]) ? 'saved' : 'seed';
        break;
      }
    }
  }

  const entries: HostEntry[] = [];
  const byKey = new Map<string, HostEntry>();
  const add = (e: HostEntry) => {
    const prev = byKey.get(e.key);
    if (prev) {
      // 같은 주소가 두 번 → 정보가 더 많은 쪽을 남김
      if (!prev.info && e.info) Object.assign(prev, { ...e, saved: prev.saved || e.saved, seed: prev.seed || e.seed });
      return;
    }
    byKey.set(e.key, e);
    entries.push(e);
  };

  for (const d of srv?.devices || []) {
    const e = serverEntry(d);
    if (e) add(e);
  }

  const probes: Promise<void>[] = [];
  for (const p of peers || []) {
    const isProvider = p.isSelf && !!providerKey;
    const key = isProvider ? providerKey! : normHost(p.ip || p.dnsName || p.name);
    if (!key) continue;
    const e: HostEntry = {
      key,
      name: p.taildesk?.name || p.name || key,
      detail: p.dnsName || p.ip || '',
      os: normOs(p.taildesk?.os || p.os),
      online: !!p.online,
      thisDevice: p.isSelf && (source === 'native' || (source === 'origin' && !origin)),
      saved: false,
      seed: false,
      info: p.taildesk ?? null,
      reach: p.taildesk ? 'ok' : trusted || !p.online ? 'none' : 'unknown',
      aliases: aliasesOf(p),
    };
    if (isProvider && !e.aliases.includes(key)) e.aliases.push(key);
    // 기본 포트·테일넷 IP 가 아닌 주소로 붙는 경우(127.0.0.1:47810 등) 주소를 같이 보여 줌
    if (key !== normHost(p.ip || '')) e.detail = [key, p.dnsName].filter(Boolean).join(' · ');
    add(e);
    // 네이티브/윈도우 앱 목록엔 TailDesk 여부가 없으니 직접 확인
    if (e.reach === 'unknown') {
      probes.push(
        probe(key).then((r) => {
          e.info = r.info;
          e.reach = r.reach;
          if (r.info) {
            e.name = r.info.name || e.name;
            e.os = normOs(r.info.os) || e.os;
          }
        }),
      );
    }
  }

  // 같은 출처 에이전트가 목록에 없으면 추가 (tailscale 을 못 쓰는 에이전트 등)
  if (origin && !entries.some((e) => e.key === origin.key || e.aliases.includes(splitKey(origin.key).host))) {
    add({
      key: origin.key,
      name: origin.info.name || origin.key,
      detail: origin.info.dnsName || origin.info.tailscaleIps[0] || origin.key,
      os: normOs(origin.info.os),
      online: true,
      thisDevice: false,
      saved: false,
      seed: false,
      info: origin.info,
      reach: 'ok',
      aliases: [origin.key],
    });
  }

  // 저장·시드 호스트: 목록과 맞춰 보고, 없으면 직접 확인
  const extras = [...new Set([...saved, ...seeds])];
  for (const k of extras) {
    const { host, port } = splitKey(k);
    const match =
      byKey.get(k) || (port === DEFAULT_PORT ? entries.find((e) => e.aliases.includes(host.replace(/^\[|\]$/g, ''))) : undefined);
    if (match) {
      if (saved.includes(k)) match.saved = true;
      if (seeds.includes(k)) match.seed = true;
      continue;
    }
    const meta = hostMeta(k);
    const e: HostEntry = {
      key: k,
      name: meta?.name || k,
      detail: k,
      os: meta?.os || 'other',
      online: null,
      thisDevice: false,
      saved: saved.includes(k),
      seed: seeds.includes(k),
      info: null,
      reach: 'unknown',
      aliases: [k],
    };
    add(e);
    probes.push(
      api.info(k, 2500).then(
        (info) => {
          e.info = info;
          e.reach = 'ok';
          e.online = true;
          e.name = info.name || k;
          e.os = normOs(info.os);
          e.detail = info.dnsName && info.dnsName !== k ? `${k} · ${info.dnsName}` : k;
        },
        (err: Error) => {
          e.reach = 'unreachable';
          e.error = err.message;
        },
      ),
    );
  }

  await Promise.all(probes);

  for (const e of entries) {
    if (e.info && (e.saved || e.seed)) rememberMeta(e.key, { name: e.name, os: e.os });
  }

  const rank = (e: HostEntry) => {
    if (e.info) return 0;
    if ((e.saved || e.seed) && e.reach === 'unreachable') return 1;
    if (e.online) return 2;
    return 3;
  };
  entries.sort((a, b) => rank(a) - rank(b) || Number(a.thisDevice) - Number(b.thisDevice) || a.name.localeCompare(b.name, 'ko'));

  const labels: Record<Discovery['source'], string> = {
    server: `TailDesk 서버 ${serverLabel(srv?.server ?? null)} 의 기기 목록`,
    native: '앱이 알려 준 테일넷 기기 목록',
    origin: providerKey ? `${providerKey} 에이전트의 테일넷 기기 목록` : '이 앱의 테일넷 기기 목록',
    saved: `${providerKey} 에이전트의 테일넷 기기 목록`,
    seed: `${providerKey} 에이전트의 테일넷 기기 목록`,
    none: '저장한 호스트만',
  };
  return { hosts: entries, source, sourceLabel: labels[source] };
}
