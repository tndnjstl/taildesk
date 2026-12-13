// 받은 파일 저장: File System Access API(showSaveFilePicker)로 디스크에 바로 흘려 쓰고,
// 앱 다리가 저장을 해 주면(안드로이드 앱: 휴대폰 '다운로드' 폴더) 그쪽으로 흘려 쓰고,
// 둘 다 없으면(사파리·파이어폭스·모바일) 메모리에 모아 Blob 다운로드(<a download>).
import { native } from '../env';
import type { DlInfo, DlSink } from './fsclient';

interface WritableLike {
  write(data: BufferSource | Blob): Promise<void>;
  close(): Promise<void>;
  abort(reason?: unknown): Promise<void>;
}

interface FileHandleLike {
  createWritable(): Promise<WritableLike>;
}

/** 앱 다리의 저장 기능 (안드로이드 앱: docs/PROTOCOL.md 5장 saveStream/saveBlob). WebView 는 blob: 다운로드를 스스로 저장하지 못한다 */
interface NativeSaver {
  saveStream?(name: string, mime: string): { write(d: Uint8Array | Blob): Promise<void>; close(name?: string): Promise<string>; abort(): Promise<void> };
  saveBlob?(blob: Blob, name: string): Promise<string>;
}
const nativeSaver = (): NativeSaver | undefined => native() as NativeSaver | undefined;

type SavePicker = (opts: { suggestedName?: string; types?: { description?: string; accept: Record<string, string[]> }[] }) => Promise<FileHandleLike>;

/** 브라우저가 저장 위치를 물어 디스크에 바로 쓸 수 있는가 */
export function canPickSave(): boolean {
  return typeof (window as unknown as { showSaveFilePicker?: SavePicker }).showSaveFilePicker === 'function' && window.isSecureContext;
}

/** Blob 다운로드가 동작하지 않는 환경 (저장 다리가 없는 옛 안드로이드 앱 웹뷰) */
export function blobDownloadBroken(): boolean {
  return native()?.app === 'android-app' && typeof nativeSaver()?.saveStream !== 'function';
}

/** 메모리에 모을 때 경고할 크기 */
export const MEMORY_WARN = 1024 * 1024 * 1024;

export interface SaveTarget extends DlSink {
  /** 'disk' = 고른 파일에 바로 씀, 'memory' = 끝나면 Blob 다운로드 */
  kind: 'disk' | 'memory';
}

/**
 * 저장할 곳 고르기. 사용자 동작(클릭) 안에서 바로 불러야 한다 (저장 대화상자).
 * 사용자가 대화상자를 취소하면 null.
 */
export async function pickSaveTarget(name: string, mime?: string): Promise<SaveTarget | null> {
  if (canPickSave()) {
    const picker = (window as unknown as { showSaveFilePicker: SavePicker }).showSaveFilePicker;
    try {
      const ext = /\.[^.]+$/.exec(name)?.[0];
      const types = ext && mime ? [{ description: name, accept: { [mime]: [ext] } }] : undefined;
      const handle = await picker({ suggestedName: name, types });
      const w = await handle.createWritable();
      return diskTarget(w);
    } catch (e) {
      if ((e as DOMException)?.name === 'AbortError') return null;
      // 사용자 동작이 지나서 막힘 등 → 메모리로
    }
  }
  return nativeTarget(name, mime) ?? memoryTarget(name, mime);
}

/** 앱 다리로 흘려 쓰기 (안드로이드 앱 → 휴대폰 '다운로드' 폴더). 다리가 없거나 파일을 못 만들면 null */
function nativeTarget(name: string, mime?: string): SaveTarget | null {
  const n = nativeSaver();
  if (typeof n?.saveStream !== 'function') return null;
  try {
    const s = n.saveStream(name, mime || '');
    return {
      kind: 'disk',
      write: (c) => s.write(c),
      close: async (info: DlInfo) => {
        await s.close(info.name || name);
      },
      abort: () => s.abort(),
    };
  } catch {
    return null;
  }
}

function diskTarget(w: WritableLike): SaveTarget {
  return {
    kind: 'disk',
    write: (c) => w.write(c as unknown as BufferSource),
    close: () => w.close(),
    abort: () => w.abort().catch(() => {}),
  };
}

/** 메모리에 모았다가 끝나면 Blob 다운로드 */
export function memoryTarget(fallbackName: string, mime?: string): SaveTarget {
  let parts: Uint8Array[] = [];
  return {
    kind: 'memory',
    write: (c) => {
      parts.push(c);
    },
    close: (info: DlInfo) => {
      const blob = new Blob(parts as BlobPart[], { type: info.mime || mime || 'application/octet-stream' });
      parts = [];
      saveBlob(blob, info.name || fallbackName);
    },
    abort: () => {
      parts = [];
    },
  };
}

/** Blob 을 파일로 내려받기 (<a download>, 앱 다리가 있으면 그쪽으로) */
export function saveBlob(blob: Blob, name: string): void {
  const n = nativeSaver();
  if (typeof n?.saveBlob === 'function') {
    void n.saveBlob(blob, name).catch(() => {}); // 실패는 앱이 토스트로 알린다
    return;
  }
  const url = URL.createObjectURL(blob);
  const a = document.createElement('a');
  a.href = url;
  a.download = name;
  a.rel = 'noopener';
  a.style.display = 'none';
  document.body.appendChild(a);
  a.click();
  a.remove();
  // 다운로드가 시작될 시간을 넉넉히 준 뒤 해제
  setTimeout(() => URL.revokeObjectURL(url), 120_000);
}

/** 파일 이름에 쓸 수 없는 글자 바꾸기 */
export function safeName(name: string): string {
  const s = name.replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_').trim();
  return s || 'file';
}

/** 2026-12-13 14-05-09 */
export function stamp(d = new Date()): string {
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}-${p(d.getMinutes())}-${p(d.getSeconds())}`;
}
