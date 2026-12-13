// 세션 녹화: 받은 영상(+소리) 트랙을 MediaRecorder 로 녹화해 파일로 저장한다.
// 크롬·엣지·파이어폭스 = webm(VP9/VP8+Opus), 사파리·WKWebView = mp4(H.264+AAC).
// 저장 위치를 고를 수 있으면(showSaveFilePicker) 녹화하면서 바로 디스크에 쓰고, 아니면 메모리에 모았다가 끝날 때 내려받기.
import { bytesText, toast } from '../dom';
import { pickSaveTarget, safeName, stamp, type SaveTarget } from './save';
import type { Viewer } from './viewer';

const CANDIDATES = [
  'video/webm;codecs=vp9,opus',
  'video/webm;codecs=vp8,opus',
  'video/webm',
  'video/mp4;codecs=avc1.42E01E,mp4a.40.2',
  'video/mp4;codecs=avc1',
  'video/mp4',
];

export function recordingSupported(): boolean {
  return typeof window.MediaRecorder === 'function';
}

function pickMime(): string {
  for (const m of CANDIDATES) {
    try {
      if (MediaRecorder.isTypeSupported(m)) return m;
    } catch {
      /* 무시 */
    }
  }
  return '';
}

export class SessionRecorder {
  private rec: MediaRecorder | null = null;
  private target: SaveTarget | null = null;
  private writing: Promise<void> = Promise.resolve();
  private bytes = 0;
  private name = '';
  startedAt = 0;
  private stopping = false;

  constructor(private readonly v: Viewer) {}

  get active(): boolean {
    return !!this.rec;
  }

  get size(): number {
    return this.bytes;
  }

  /** 녹화 시작 (도구 막대 버튼 클릭 안에서 불러야 저장 위치를 물을 수 있다) */
  async start(): Promise<void> {
    if (this.rec) return;
    if (!recordingSupported()) {
      toast('이 브라우저는 녹화를 지원하지 않습니다', { level: 'warn' });
      return;
    }
    const stream = this.v.recordStream();
    if (!stream || !stream.getVideoTracks().length) {
      toast('아직 받은 화면이 없어 녹화할 수 없습니다', { level: 'warn' });
      return;
    }
    const mime = pickMime();
    const ext = mime.startsWith('video/mp4') ? 'mp4' : 'webm';
    const host = this.v.hostInfo?.name || this.v.key;
    this.name = safeName(`TailDesk 녹화 ${host} ${stamp()}.${ext}`);
    const target = await pickSaveTarget(this.name, mime ? mime.split(';')[0] : `video/${ext}`);
    if (!target) return;
    let rec: MediaRecorder;
    try {
      rec = new MediaRecorder(stream, { mimeType: mime || undefined, videoBitsPerSecond: 6_000_000 });
    } catch (e) {
      try {
        rec = new MediaRecorder(stream);
      } catch {
        void target.abort('');
        toast(`녹화를 시작하지 못했습니다: ${(e as Error).message}`, { level: 'error' });
        return;
      }
    }
    this.target = target;
    this.bytes = 0;
    this.stopping = false;
    this.rec = rec;
    rec.ondataavailable = (ev) => {
      const b = ev.data;
      if (!b || !b.size) return;
      this.bytes += b.size;
      this.writing = this.writing.then(async () => {
        try {
          await target.write(new Uint8Array(await b.arrayBuffer()));
        } catch (err) {
          toast(`녹화 파일에 쓰지 못했습니다: ${(err as Error).message}`, { level: 'error' });
          this.stop();
        }
      });
      this.v.toolbar.update();
    };
    rec.onstop = () => void this.finish();
    rec.onerror = () => {
      toast('녹화 중 오류가 나서 멈췄습니다', { level: 'error' });
      this.stop();
    };
    // 트랙이 끝나면(연결 끊김) 녹화도 마무리
    for (const t of stream.getTracks()) t.addEventListener('ended', () => this.stop(), { once: true });
    rec.start(1000);
    this.startedAt = performance.now();
    toast(target.kind === 'disk' ? '녹화를 시작했습니다 — 고른 파일에 바로 저장합니다' : '녹화를 시작했습니다 — 멈추면 파일로 내려받습니다', { level: 'ok', ms: 3000 });
    this.v.toolbar.update();
    this.v.renderRecBadge();
  }

  stop(): void {
    const r = this.rec;
    if (!r || this.stopping) return;
    this.stopping = true;
    try {
      if (r.state !== 'inactive') r.stop();
      else void this.finish();
    } catch {
      void this.finish();
    }
  }

  private async finish(): Promise<void> {
    const target = this.target;
    const rec = this.rec;
    if (!rec || !target) return;
    this.rec = null;
    this.target = null;
    await this.writing;
    const secs = Math.round((performance.now() - this.startedAt) / 1000);
    try {
      await target.close({ name: this.name, total: this.bytes, zip: false, files: 1, mime: rec.mimeType || undefined });
      toast(`녹화 저장: ${this.name} (${Math.floor(secs / 60)}분 ${secs % 60}초, ${bytesText(this.bytes)})${target.kind === 'memory' ? ' — 브라우저의 다운로드 폴더를 확인하세요' : ''}`, { level: 'ok', ms: 7000 });
    } catch (e) {
      toast(`녹화를 저장하지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
    this.v.toolbar.update();
    this.v.renderRecBadge();
  }

  /** "01:23" */
  elapsedText(): string {
    const s = Math.max(0, Math.floor((performance.now() - this.startedAt) / 1000));
    const p = (n: number) => String(n).padStart(2, '0');
    return s >= 3600 ? `${Math.floor(s / 3600)}:${p(Math.floor(s / 60) % 60)}:${p(s % 60)}` : `${p(Math.floor(s / 60))}:${p(s % 60)}`;
  }
}
