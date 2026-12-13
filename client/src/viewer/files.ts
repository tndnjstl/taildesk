// 파일 올리기 (docs/PROTOCOL.md 2.3): begin → 64KiB 이하 바이너리들 → end, 결과는 control 의 fileStatus.
// begin 의 dir 로 원격 폴더를 고를 수 있다 (파일 관리자). 없으면 원격 콘솔 사용자의 다운로드 폴더.
// bufferedAmount 가 1MiB 를 넘으면 bufferedamountlow 를 기다린다. 한 번에 파일 하나씩.
import { bytesText, toast } from '../dom';
import { FILE_CHUNK, type FileControl } from '../proto';
import type { Viewer } from './viewer';

const HIGH_WATER = 1024 * 1024;
const LOW_WATER = 256 * 1024;
const READ_BLOCK = 960 * 1024;
/**
 * 실제로 보내는 조각 크기. 규약 상한은 64KiB(FILE_CHUNK)지만, 에이전트의 webrtc-rs 0.12 는 데이터채널 읽기 버퍼가
 * u16::MAX(65535) 바이트라서 정확히 65536 바이트 메시지를 받으면 채널이 닫힌다(시험으로 확인). 여유 있게 60KiB.
 */
const SEND_CHUNK = Math.min(FILE_CHUNK, 60 * 1024);

export type UploadState = 'queued' | 'sending' | 'waiting' | 'done' | 'error' | 'canceled';

export interface Upload {
  id: string;
  file: File;
  sent: number;
  state: UploadState;
  path?: string;
  error?: string;
  startedAt: number;
  /** 저장할 원격 폴더 (없으면 다운로드 폴더) */
  dir?: string;
}

let seq = 0;

export class FileUploader {
  list: Upload[] = [];
  private running = false;
  private waiters = new Map<string, (r: { ok: boolean; path?: string; error?: string }) => void>();
  private canceled = new Set<string>();
  private listeners = new Set<() => void>();

  constructor(private v: Viewer) {}

  destroy(): void {
    for (const u of this.list) if (u.state === 'queued' || u.state === 'sending' || u.state === 'waiting') this.canceled.add(u.id);
    this.listeners.clear();
  }

  onChange(fn: () => void): () => void {
    this.listeners.add(fn);
    return () => this.listeners.delete(fn);
  }

  private changed(): void {
    for (const l of this.listeners) l();
    this.v.toolbar?.update();
  }

  get active(): Upload | undefined {
    return this.list.find((u) => u.state === 'sending' || u.state === 'waiting');
  }

  get pendingCount(): number {
    return this.list.filter((u) => u.state === 'queued' || u.state === 'sending' || u.state === 'waiting').length;
  }

  add(files: File[], dir?: string): void {
    if (this.v.viewOnly) {
      toast('보기 전용 상태에서는 파일을 보낼 수 없습니다', { level: 'warn' });
      return;
    }
    for (const file of files) {
      if (!file.size && !file.type && file.name && !/\./.test(file.name)) {
        // 폴더를 끌어다 놓으면 크기 0 인 항목이 온다
        toast(`'${file.name}' 은 폴더라서 보낼 수 없습니다 (파일만 가능)`, { level: 'warn' });
        continue;
      }
      this.list.push({ id: `f${Date.now().toString(36)}${(seq++).toString(36)}`, file, sent: 0, state: 'queued', startedAt: 0, dir });
    }
    // 오래된 완료 항목 정리
    if (this.list.length > 30) this.list = this.list.filter((u, i) => i >= this.list.length - 30 || u.state === 'queued' || u.state === 'sending');
    this.changed();
    void this.run();
  }

  cancel(id: string): void {
    const u = this.list.find((x) => x.id === id);
    if (!u) return;
    if (u.state === 'queued') {
      u.state = 'canceled';
      this.changed();
    } else if (u.state === 'sending' || u.state === 'waiting') {
      this.canceled.add(id);
    }
  }

  clearDone(): void {
    this.list = this.list.filter((u) => u.state === 'queued' || u.state === 'sending' || u.state === 'waiting');
    this.changed();
  }

  /** control 채널의 fileStatus */
  onStatus(m: { id: string; ok: boolean; path?: string; error?: string; received: number }): void {
    const w = this.waiters.get(m.id);
    if (w) {
      this.waiters.delete(m.id);
      w(m);
      return;
    }
    // 기다리지 않던 결과(전송 중 오류 등)
    const u = this.list.find((x) => x.id === m.id);
    if (u && !m.ok) {
      u.state = 'error';
      u.error = m.error || '원격에서 거부했습니다';
      this.canceled.add(m.id);
      this.changed();
    }
  }

  /** 연결이 끊김: 보내던 것은 실패 처리 */
  onDisconnected(): void {
    for (const [id, w] of this.waiters) {
      w({ ok: false, error: '연결이 끊겼습니다' });
      this.waiters.delete(id);
    }
    for (const u of this.list) if (u.state === 'sending') this.canceled.add(u.id);
  }

  private async run(): Promise<void> {
    if (this.running) return;
    this.running = true;
    try {
      for (;;) {
        const u = this.list.find((x) => x.state === 'queued');
        if (!u) break;
        await this.send(u);
      }
    } finally {
      this.running = false;
    }
  }

  private async send(u: Upload): Promise<void> {
    const dc = this.v.session.file;
    if (!dc || dc.readyState !== 'open') {
      u.state = 'error';
      u.error = '연결되어 있지 않습니다';
      this.changed();
      return;
    }
    u.state = 'sending';
    u.startedAt = performance.now();
    this.changed();
    dc.bufferedAmountLowThreshold = LOW_WATER;
    const fail = (msg: string) => {
      u.state = this.canceled.has(u.id) && msg === '취소됨' ? 'canceled' : 'error';
      u.error = msg;
      this.changed();
    };
    try {
      const begin: FileControl = { t: 'begin', id: u.id, name: u.file.name, size: u.file.size };
      if (u.dir) begin.dir = u.dir;
      dc.send(JSON.stringify(begin));
      let lastUi = 0;
      for (let off = 0; off < u.file.size; off += READ_BLOCK) {
        const buf = new Uint8Array(await u.file.slice(off, off + READ_BLOCK).arrayBuffer());
        for (let o = 0; o < buf.byteLength; o += SEND_CHUNK) {
          if (this.canceled.has(u.id)) {
            if (dc.readyState === 'open') dc.send(JSON.stringify({ t: 'cancel', id: u.id }));
            fail((u.state as UploadState) === 'error' ? u.error || '실패' : '취소됨');
            return;
          }
          if (dc.readyState !== 'open') throw new Error('연결이 끊겼습니다');
          if (dc.bufferedAmount > HIGH_WATER) await waitLow(dc);
          const piece = buf.subarray(o, Math.min(o + SEND_CHUNK, buf.byteLength));
          dc.send(piece);
          u.sent = off + o + piece.byteLength;
          const now = performance.now();
          if (now - lastUi > 150) {
            lastUi = now;
            this.changed();
          }
        }
      }
      dc.send(JSON.stringify({ t: 'end', id: u.id }));
      u.state = 'waiting';
      this.changed();
      const r = await new Promise<{ ok: boolean; path?: string; error?: string }>((resolve) => {
        this.waiters.set(u.id, resolve);
        setTimeout(() => {
          if (this.waiters.delete(u.id)) resolve({ ok: false, error: '원격 PC 가 결과를 알려 주지 않았습니다' });
        }, 60_000);
      });
      if (r.ok) {
        u.state = 'done';
        u.path = r.path;
        toast(`${u.file.name} 보냄 → ${r.path || '다운로드 폴더'}`, { level: 'ok', ms: 6000 });
      } else {
        u.state = 'error';
        u.error = r.error || '실패';
        toast(`${u.file.name} 보내기 실패: ${u.error}`, { level: 'error' });
      }
      this.changed();
    } catch (e) {
      fail((e as Error).message || '실패');
      toast(`${u.file.name} 보내기 실패: ${(e as Error).message}`, { level: 'error' });
    } finally {
      this.canceled.delete(u.id);
    }
  }
}

function waitLow(dc: RTCDataChannel): Promise<void> {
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

export function uploadText(u: Upload): string {
  const size = bytesText(u.file.size);
  switch (u.state) {
    case 'queued':
      return `대기 · ${size}`;
    case 'sending': {
      const pct = u.file.size ? Math.floor((u.sent / u.file.size) * 100) : 100;
      const secs = (performance.now() - u.startedAt) / 1000;
      const rate = secs > 0.3 ? u.sent / secs : 0;
      return `${pct}% · ${bytesText(u.sent)} / ${size}${rate ? ` · ${bytesText(rate)}/s` : ''}`;
    }
    case 'waiting':
      return `저장 확인 중 · ${size}`;
    case 'done':
      return `완료 → ${u.path || '다운로드 폴더'}`;
    case 'error':
      return `실패: ${u.error || ''}`;
    case 'canceled':
      return '취소됨';
  }
}
