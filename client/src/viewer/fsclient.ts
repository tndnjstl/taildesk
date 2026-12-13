// fs 데이터채널 클라이언트 (docs/PROTOCOL.md 2.4): 요청마다 id, 응답도 같은 id.
// 바이너리 = 앞 4바이트 id(big-endian) + 데이터. 내려받기는 dlBegin → 조각들 → dlEnd(실패·취소는 error).
// 받은 바이트를 저장한 뒤 1MiB 마다 ack 를 보내 에이전트 창(8MiB)을 연다 → 저장이 느리면 자연히 천천히 받는다.
import { FS_ACK_EVERY, FS_CHUNK, type FsEntry, type FsErrorCode, type FsPlace, type FsRequest, type FsResponse } from '../proto';
import type { RemoteSession } from '../session';

/** 오류 응답 (code 로 구분) */
export class FsError extends Error {
  constructor(
    message: string,
    readonly code: FsErrorCode | string = '',
  ) {
    super(message);
  }
}

export interface DlInfo {
  name: string;
  /** 정확한 크기 (파일 하나·이미지). zip 이면 없음 */
  size?: number;
  /** 진행률용 대략 크기 */
  total: number;
  zip: boolean;
  files: number;
  mime?: string;
}

/** 내려받은 데이터를 받을 곳 (파일 저장·메모리) */
export interface DlSink {
  begin?(info: DlInfo): Promise<void> | void;
  write(chunk: Uint8Array): Promise<void> | void;
  close(info: DlInfo): Promise<void> | void;
  abort(reason: string): Promise<void> | void;
}

export type DlState = 'starting' | 'running' | 'saving' | 'done' | 'error' | 'canceled';

/** 진행 중인 내려받기 하나 */
export class Download {
  info: DlInfo | null = null;
  received = 0;
  state: DlState = 'starting';
  error = '';
  skipped: string[] = [];
  readonly startedAt = performance.now();
  finishedAt = 0;
  readonly done: Promise<void>;
  private resolve!: () => void;
  private acked = 0;
  /** 조각 저장을 차례로 잇는 사슬 */
  chain: Promise<void> = Promise.resolve();
  onChange?: () => void;

  constructor(
    readonly id: number,
    readonly label: string,
    readonly sink: DlSink,
    private readonly fs: FsClient,
  ) {
    this.done = new Promise((r) => (this.resolve = r));
  }

  get active(): boolean {
    return this.state === 'starting' || this.state === 'running' || this.state === 'saving';
  }

  /** 0~1 (모르면 -1) */
  get progress(): number {
    const t = this.info?.size ?? this.info?.total ?? 0;
    if (this.state === 'done') return 1;
    return t > 0 ? Math.min(1, this.received / t) : -1;
  }

  cancel(): void {
    if (!this.active) return;
    this.fs.send({ t: 'cancel', id: this.id });
    // 응답(error canceled)이 오지 않아도 정리되도록
    this.finish('canceled', '취소됨');
  }

  /** @internal 바이너리 조각 */
  data(chunk: Uint8Array): void {
    if (!this.active) return;
    this.chain = this.chain.then(async () => {
      if (!this.active) return;
      try {
        await this.sink.write(chunk);
      } catch (e) {
        this.fs.send({ t: 'cancel', id: this.id });
        this.finish('error', `저장하지 못했습니다: ${(e as Error).message || e}`);
        return;
      }
      this.received += chunk.byteLength;
      if (this.received - this.acked >= FS_ACK_EVERY) {
        this.acked = this.received;
        this.fs.send({ t: 'ack', id: this.id, received: this.received });
      }
      this.changed();
    });
  }

  /** @internal 텍스트 응답 */
  message(m: FsResponse): void {
    if (!this.active) return;
    if (m.t === 'dlBegin') {
      this.info = { name: m.name, size: m.size, total: m.total, zip: m.zip, files: m.files, mime: m.mime };
      this.state = 'running';
      const info = this.info;
      this.chain = this.chain.then(async () => {
        try {
          await this.sink.begin?.(info);
        } catch (e) {
          this.fs.send({ t: 'cancel', id: this.id });
          this.finish('error', `저장을 시작하지 못했습니다: ${(e as Error).message || e}`);
        }
      });
      this.changed();
    } else if (m.t === 'dlEnd') {
      this.skipped = m.skipped || [];
      this.chain = this.chain.then(async () => {
        if (!this.active) return;
        this.state = 'saving';
        this.changed();
        try {
          await this.sink.close(this.info || { name: this.label, total: this.received, zip: false, files: 1 });
          this.finish('done', '');
        } catch (e) {
          this.finish('error', `저장하지 못했습니다: ${(e as Error).message || e}`);
        }
      });
    } else if (m.t === 'error') {
      const canceled = m.code === 'canceled';
      this.chain = this.chain.then(() => this.finish(canceled ? 'canceled' : 'error', m.message || '실패'));
    }
  }

  /** @internal 채널이 끊김 */
  lost(): void {
    this.finish('error', '연결이 끊겼습니다');
  }

  private finish(state: DlState, error: string): void {
    if (!this.active) return;
    this.state = state;
    this.error = error;
    this.finishedAt = performance.now();
    if (state !== 'done') {
      try {
        void Promise.resolve(this.sink.abort(error)).catch(() => {});
      } catch {
        /* 무시 */
      }
    }
    this.fs.forget(this.id);
    this.changed();
    this.resolve();
  }

  private changed(): void {
    this.onChange?.();
    this.fs.changed();
  }
}

interface Waiter {
  resolve: (m: FsResponse) => void;
  reject: (e: Error) => void;
  timer: number;
  /** 목록: 나눠 온 조각 모으기 */
  list?: { path: string; parent?: string; entries: FsEntry[]; truncated: boolean };
}

export interface Places {
  sep: string;
  home: string;
  user: string;
  places: FsPlace[];
  roots: FsPlace[];
}

export interface Listing {
  path: string;
  parent?: string;
  entries: FsEntry[];
  truncated: boolean;
}

const HIGH_WATER = 1024 * 1024;
const LOW_WATER = 256 * 1024;

export class FsClient {
  open = false;
  private nextId = 1;
  private waiters = new Map<number, Waiter>();
  private dls = new Map<number, Download>();
  /** 화면에 보일 내려받기 목록 (끝난 것 포함) */
  downloads: Download[] = [];
  private listeners = new Set<() => void>();
  private openListeners = new Set<(open: boolean) => void>();

  constructor(private readonly session: RemoteSession) {}

  onChange(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  /** 채널 열림/닫힘 */
  onOpenChange(fn: (open: boolean) => void): () => void {
    this.openListeners.add(fn);
    return () => this.openListeners.delete(fn);
  }

  /** @internal */
  changed(): void {
    for (const l of this.listeners) l();
  }

  get activeDownloads(): number {
    return this.downloads.filter((d) => d.active).length;
  }

  clearDone(): void {
    this.downloads = this.downloads.filter((d) => d.active);
    this.changed();
  }

  /** session 의 fsState */
  setOpen(open: boolean): void {
    if (this.open === open) return;
    this.open = open;
    if (!open) {
      for (const [id, w] of this.waiters) {
        clearTimeout(w.timer);
        w.reject(new FsError('연결이 끊겼습니다'));
        this.waiters.delete(id);
      }
      for (const d of [...this.dls.values()]) d.lost();
      this.dls.clear();
    }
    for (const l of this.openListeners) l(open);
    this.changed();
  }

  /** session 의 fs 메시지 */
  onMessage(data: string | ArrayBuffer): void {
    if (typeof data !== 'string') {
      if (data.byteLength < 4) return;
      const id = new DataView(data).getUint32(0, false);
      this.dls.get(id)?.data(new Uint8Array(data, 4));
      return;
    }
    let m: FsResponse;
    try {
      m = JSON.parse(data) as FsResponse;
    } catch {
      return;
    }
    const d = this.dls.get(m.id);
    if (d) {
      d.message(m);
      return;
    }
    const w = this.waiters.get(m.id);
    if (!w) return;
    if (m.t === 'list' && w.list) {
      // 나눠 온 조각 모으기 → 마지막 조각에서 전체를 한 응답으로
      w.list.path = m.path;
      w.list.parent = m.parent;
      for (const e of m.entries) w.list.entries.push(e);
      w.list.truncated ||= !!m.truncated;
      if (!m.done) return;
      m = { t: 'list', id: m.id, path: w.list.path, parent: w.list.parent, entries: w.list.entries, done: true, truncated: w.list.truncated };
    }
    clearTimeout(w.timer);
    this.waiters.delete(m.id);
    if (m.t === 'error') w.reject(new FsError(m.message || '실패', m.code || ''));
    else w.resolve(m);
  }

  /** @internal */
  send(req: FsRequest): boolean {
    const dc = this.session.fs;
    if (!dc || dc.readyState !== 'open') return false;
    dc.send(JSON.stringify(req));
    return true;
  }

  /** @internal 끝난 내려받기 정리 */
  forget(id: number): void {
    this.dls.delete(id);
  }

  private id(): number {
    const id = this.nextId++;
    if (this.nextId > 0x7fffffff) this.nextId = 1;
    return id;
  }

  private request(make: (id: number) => FsRequest, timeoutMs = 30_000, list = false): Promise<FsResponse> {
    const id = this.id();
    return new Promise((resolve, reject) => {
      if (!this.send(make(id))) {
        reject(new FsError('원격 파일 채널이 열려 있지 않습니다'));
        return;
      }
      const timer = window.setTimeout(() => {
        if (this.waiters.delete(id)) reject(new FsError('원격 PC 가 응답하지 않습니다'));
      }, timeoutMs);
      this.waiters.set(id, { resolve, reject, timer, list: list ? { path: '', entries: [], truncated: false } : undefined });
    });
  }

  async places(): Promise<Places> {
    const m = await this.request((id) => ({ t: 'places', id }));
    if (m.t !== 'places') throw new FsError('잘못된 응답');
    return { sep: m.sep, home: m.home, user: m.user, places: m.places, roots: m.roots };
  }

  async list(path: string): Promise<Listing> {
    const m = await this.request((id) => ({ t: 'list', id, path }), 60_000, true);
    if (m.t !== 'list') throw new FsError('잘못된 응답');
    return { path: m.path, parent: m.parent, entries: m.entries, truncated: !!m.truncated };
  }

  async mkdir(dir: string, name: string): Promise<string> {
    const m = await this.request((id) => ({ t: 'mkdir', id, dir, name }));
    return m.t === 'ok' ? m.path || '' : '';
  }

  async rename(path: string, name: string): Promise<string> {
    const m = await this.request((id) => ({ t: 'rename', id, path, name }));
    return m.t === 'ok' ? m.path || '' : '';
  }

  /** 지우기. trash 면 휴지통 (실패하면 FsError code "trashUnavailable") */
  async remove(paths: string[], trash: boolean): Promise<string> {
    const m = await this.request((id) => ({ t: 'delete', id, paths, trash }), 180_000);
    return m.t === 'ok' ? m.message || '' : '';
  }

  /** 내려받기 시작. 파일 하나면 그대로, 여러 개·폴더면 zip(zipName) */
  download(paths: string[], zipName: string | undefined, label: string, sink: DlSink): Download {
    const id = this.id();
    const d = new Download(id, label, sink, this);
    this.dls.set(id, d);
    this.downloads.push(d);
    if (this.downloads.length > 40) this.downloads = this.downloads.filter((x, i) => x.active || i >= this.downloads.length - 40);
    if (!this.send({ t: 'download', id, paths, zipName })) d.lost();
    this.changed();
    return d;
  }

  /** 원격 클립보드 이미지(PNG) 받기 */
  async clipImage(seq: number): Promise<Blob> {
    const id = this.id();
    const parts: Uint8Array[] = [];
    let mime = 'image/png';
    const sink: DlSink = {
      begin: (info) => {
        if (info.mime) mime = info.mime;
      },
      write: (c) => {
        parts.push(c);
      },
      close: () => {},
      abort: () => {},
    };
    const d = new Download(id, 'clipboard.png', sink, this);
    this.dls.set(id, d);
    if (!this.send({ t: 'clipImage', id, seq })) d.lost();
    await d.done;
    if (d.state !== 'done') throw new FsError(d.error || '이미지를 받지 못했습니다');
    return new Blob(parts as BlobPart[], { type: mime });
  }

  /** 원격 클립보드에 PNG 넣기 (조각 ≤ 60KiB, bufferedAmount 흐름 제어) */
  async putClipImage(png: Uint8Array): Promise<void> {
    const dc = this.session.fs;
    if (!dc || dc.readyState !== 'open') throw new FsError('원격 파일 채널이 열려 있지 않습니다');
    const id = this.id();
    const result = new Promise<FsResponse>((resolve, reject) => {
      const timer = window.setTimeout(() => {
        if (this.waiters.delete(id)) reject(new FsError('원격 PC 가 응답하지 않습니다'));
      }, 120_000);
      this.waiters.set(id, { resolve, reject, timer });
    });
    dc.send(JSON.stringify({ t: 'putClipImage', id, size: png.byteLength } satisfies FsRequest));
    dc.bufferedAmountLowThreshold = LOW_WATER;
    const step = FS_CHUNK - 4;
    for (let o = 0; o < png.byteLength; o += step) {
      if (dc.readyState !== 'open') break;
      if (dc.bufferedAmount > HIGH_WATER) await waitLow(dc);
      const piece = png.subarray(o, Math.min(o + step, png.byteLength));
      const buf = new Uint8Array(4 + piece.byteLength);
      new DataView(buf.buffer).setUint32(0, id, false);
      buf.set(piece, 4);
      dc.send(buf);
    }
    await result;
  }
}

export function waitLow(dc: RTCDataChannel): Promise<void> {
  return new Promise((resolve, reject) => {
    const done = () => {
      dc.removeEventListener('bufferedamountlow', done);
      dc.removeEventListener('close', closed);
      resolve();
    };
    const closed = () => {
      dc.removeEventListener('bufferedamountlow', done);
      dc.removeEventListener('close', closed);
      reject(new Error('연결이 끊겼습니다'));
    };
    dc.addEventListener('bufferedamountlow', done);
    dc.addEventListener('close', closed);
  });
}
