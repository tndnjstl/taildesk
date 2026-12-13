// 클립보드 이미지(PNG) 주고받기 (fs 채널).
// - 원격 → 이 기기: control `clipImage{seq}` 알림 → 필요할 때 fs `clipImage` 로 받아
//   navigator.clipboard.write(이미지) (보안 컨텍스트에서 사용자 동작 안에서만 됨). 안 되면 클립보드 패널에서 미리보기·저장.
// - 이 기기 → 원격: 붙여넣기(이미지)·파일 고르기·내 클립보드 읽기 → PNG 로 바꿔 fs `putClipImage`.
import { bytesText, toast } from '../dom';
import { settings } from '../settings';
import { saveBlob, stamp } from './save';
import type { Viewer } from './viewer';

export interface RemoteClipImage {
  seq: number;
  size: number;
  width: number;
  height: number;
}

/** 원격 PC 가 받는 최대 크기 (에이전트 MAX_CLIP_IMAGE) */
const MAX_PUT = 32 * 1024 * 1024;

export function canWriteImageClipboard(): boolean {
  return window.isSecureContext && !!navigator.clipboard?.write && typeof ClipboardItem !== 'undefined';
}

export function canReadImageClipboard(): boolean {
  return window.isSecureContext && !!navigator.clipboard?.read;
}

export class ClipImages {
  remote: RemoteClipImage | null = null;
  /** 받은 이미지 (미리보기·저장용) */
  blob: Blob | null = null;
  url = '';
  unread = false;
  busy = false;
  private fetching: Promise<Blob> | null = null;
  private lastToast = 0;
  /** 우리가 방금 올린 이미지의 크기 (되돌아온 알림은 알리지 않음) */
  private justSent = 0;

  constructor(private readonly v: Viewer) {}

  get supported(): boolean {
    return this.v.features.has('clipImage') && this.v.fs.open;
  }

  /** control `clipImage` */
  onNotice(m: RemoteClipImage): void {
    if (this.remote?.seq === m.seq) return;
    this.remote = m;
    this.clearBlob();
    if (this.justSent && this.justSent === m.size) {
      // 내가 넣은 이미지가 되돌아온 것
      this.justSent = 0;
      this.v.toolbar.update();
      return;
    }
    this.unread = true;
    this.v.toolbar.update();
    if (settings().clipboardSync && Date.now() - this.lastToast > 5000) {
      this.lastToast = Date.now();
      toast(`원격 PC 에서 이미지를 복사했습니다 (${m.width}×${m.height}, ${bytesText(m.size)})`, {
        ms: 8000,
        action: canWriteImageClipboard() ? { label: '여기에 복사', run: () => void this.copyToLocal() } : { label: '보기', run: () => this.v.toolbar.openPanel('clipboard') },
      });
    }
  }

  private clearBlob(): void {
    if (this.url) URL.revokeObjectURL(this.url);
    this.url = '';
    this.blob = null;
    this.fetching = null;
  }

  /** 원격 이미지 받기 (한 번만) */
  fetch(): Promise<Blob> {
    const r = this.remote;
    if (!r) return Promise.reject(new Error('원격 클립보드에 이미지가 없습니다'));
    if (this.blob) return Promise.resolve(this.blob);
    if (this.fetching) return this.fetching;
    const seq = r.seq;
    this.busy = true;
    this.v.toolbar.update();
    this.fetching = this.v.fs
      .clipImage(seq)
      .then((b) => {
        if (this.remote?.seq === seq) {
          this.blob = b;
          this.url = URL.createObjectURL(b);
          this.unread = false;
        }
        return b;
      })
      .finally(() => {
        this.busy = false;
        if (this.remote?.seq === seq) this.fetching = null;
        this.v.toolbar.update();
      });
    return this.fetching;
  }

  /** 이 기기 클립보드에 넣기 (클릭 안에서 불러야 함). 성공 여부 */
  async copyToLocal(): Promise<boolean> {
    if (!canWriteImageClipboard()) {
      toast('이 환경에서는 이미지를 클립보드에 넣을 수 없습니다 — 클립보드 패널에서 저장해 주세요', { level: 'warn' });
      this.v.toolbar.openPanel('clipboard');
      return false;
    }
    try {
      // 사파리는 사용자 동작 안에서 ClipboardItem 을 만들어야 하므로 Promise 를 그대로 넘긴다
      const p = this.fetch().then((b) => (b.type === 'image/png' ? b : new Blob([b], { type: 'image/png' })));
      await navigator.clipboard.write([new ClipboardItem({ 'image/png': p })]);
      this.unread = false;
      this.v.toolbar.update();
      toast('이미지를 이 기기 클립보드에 복사했습니다', { level: 'ok' });
      return true;
    } catch (e) {
      toast(`이미지를 복사하지 못했습니다: ${(e as Error).message || e}`, { level: 'warn' });
      return false;
    }
  }

  async save(): Promise<void> {
    try {
      const b = await this.fetch();
      saveBlob(b, `원격 클립보드 ${stamp()}.png`);
    } catch (e) {
      toast(`이미지를 받지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
  }

  /** 이미지(아무 형식) → PNG 로 바꿔 원격 클립보드에 넣기 */
  async send(img: Blob): Promise<boolean> {
    if (this.v.viewOnly) {
      this.v.toastViewOnly();
      return false;
    }
    if (!this.supported) {
      toast('이 원격 PC 는 이미지 클립보드를 지원하지 않습니다', { level: 'warn' });
      return false;
    }
    try {
      const png = await toPng(img);
      if (png.byteLength > MAX_PUT) {
        toast(`이미지가 너무 큽니다 (${bytesText(png.byteLength)}, 최대 ${bytesText(MAX_PUT)})`, { level: 'warn' });
        return false;
      }
      this.justSent = png.byteLength;
      await this.v.fs.putClipImage(png);
      toast('원격 클립보드에 이미지를 넣었습니다 — 원격에서 붙여넣으세요', { level: 'ok' });
      return true;
    } catch (e) {
      this.justSent = 0;
      toast(`이미지를 보내지 못했습니다: ${(e as Error).message}`, { level: 'error' });
      return false;
    }
  }

  /** 이 기기 클립보드의 이미지 보내기 (클릭 안에서) */
  async sendLocalClipboard(): Promise<void> {
    if (!canReadImageClipboard()) {
      toast('이 환경에서는 클립보드 이미지를 읽을 수 없습니다 — 이미지를 고르거나 화면에 붙여넣어 주세요', { level: 'warn' });
      return;
    }
    try {
      const items = await navigator.clipboard.read();
      for (const it of items) {
        const type = it.types.find((t) => t.startsWith('image/'));
        if (type) {
          await this.send(await it.getType(type));
          return;
        }
      }
      toast('클립보드에 이미지가 없습니다', { level: 'warn' });
    } catch (e) {
      toast(`클립보드를 읽지 못했습니다: ${(e as Error).message || '권한 거부'}`, { level: 'warn' });
    }
  }

  destroy(): void {
    this.clearBlob();
  }
}

/** 이미지 → PNG 바이트 (이미 PNG 면 그대로) */
export async function toPng(img: Blob): Promise<Uint8Array> {
  const head = new Uint8Array(await img.slice(0, 8).arrayBuffer());
  const isPng = head.length === 8 && head[0] === 0x89 && head[1] === 0x50 && head[2] === 0x4e && head[3] === 0x47;
  if (isPng) return new Uint8Array(await img.arrayBuffer());
  const bmp = await createImageBitmap(img);
  const c = document.createElement('canvas');
  c.width = bmp.width;
  c.height = bmp.height;
  const ctx = c.getContext('2d');
  if (!ctx) throw new Error('이미지를 변환할 수 없습니다');
  ctx.drawImage(bmp, 0, 0);
  bmp.close();
  const out = await new Promise<Blob | null>((r) => c.toBlob(r, 'image/png'));
  if (!out) throw new Error('PNG 로 바꾸지 못했습니다');
  return new Uint8Array(await out.arrayBuffer());
}
