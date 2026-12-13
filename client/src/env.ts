// 실행 환경: 네이티브 다리(window.taildeskNative), 플랫폼·브라우저 판별, hello 에 넣을 ClientInfo.
import type { ClientInfo } from './proto';

export interface NativePeer {
  name: string;
  dnsName: string;
  ip: string;
  os: string;
  online: boolean;
  isSelf: boolean;
}

/** docs/PROTOCOL.md 5장 */
export interface TaildeskNative {
  platform: 'macos' | 'windows' | 'android';
  app: 'mac-app' | 'win-app' | 'android-app';
  peers(): Promise<NativePeer[] | null>;
  clipboardRead(): Promise<string>;
  clipboardWrite(text: string): Promise<void>;
  seedHosts?(): Promise<string[]>;
}

declare global {
  interface Window {
    taildeskNative?: TaildeskNative;
  }
}

/** 앱이 다리를 늦게(페이지 로드 후) 넣을 수도 있으므로 매번 새로 읽는다. */
export function native(): TaildeskNative | undefined {
  const n = window.taildeskNative;
  return n && typeof n === 'object' ? n : undefined;
}

export type Platform = 'macos' | 'windows' | 'android' | 'ios' | 'linux' | 'web';

const ua = navigator.userAgent;

export function localPlatform(): Platform {
  const n = native();
  if (n?.platform) return n.platform;
  if (/Android/i.test(ua)) return 'android';
  if (/iPhone|iPad|iPod/i.test(ua) || (/Macintosh/i.test(ua) && navigator.maxTouchPoints > 1)) return 'ios';
  if (/Mac OS X|Macintosh/i.test(ua)) return 'macos';
  if (/Windows/i.test(ua)) return 'windows';
  if (/Linux|CrOS|X11/i.test(ua)) return 'linux';
  return 'web';
}

export const isMac = (): boolean => localPlatform() === 'macos';

function browserName(): string {
  if (/SamsungBrowser/i.test(ua)) return '삼성 인터넷';
  if (/Whale\//i.test(ua)) return '웨일';
  if (/Edg\//i.test(ua)) return '엣지';
  if (/OPR\//i.test(ua)) return '오페라';
  if (/Firefox\//i.test(ua)) return '파이어폭스';
  if (/; wv\)/i.test(ua)) return '웹뷰';
  if (/Chrome\//i.test(ua) || /CriOS/i.test(ua)) return '크롬';
  if (/Safari\//i.test(ua)) return '사파리';
  return '브라우저';
}

export const PLATFORM_LABEL: Record<string, string> = {
  macos: '맥',
  windows: '윈도우',
  android: '안드로이드',
  ios: 'iOS',
  linux: '리눅스',
  web: '웹',
  cli: 'CLI',
};

export const APP_LABEL: Record<string, string> = {
  web: '웹',
  'mac-app': '맥 앱',
  'win-app': '윈도우 앱',
  'android-app': '안드로이드 앱',
  cli: 'CLI',
};

export function clientInfo(): ClientInfo {
  const n = native();
  const platform = localPlatform();
  const app = n?.app || 'web';
  const name = n ? APP_LABEL[app] || '앱' : `${PLATFORM_LABEL[platform] || '웹'} · ${browserName()}`;
  return { name, platform, app };
}

/** 주 입력이 손가락인가 (폰·태블릿). */
export function isTouchPrimary(): boolean {
  // 폰·태블릿은 터치 화면을 기본으로. S펜 기기(갤럭시 울트라 등)는 펜 때문에 any-pointer:fine 이 참이라
  // 미디어 쿼리만으로 판정하면 데스크톱 화면이 돼서 키보드·특수키·메뉴가 사라진다.
  const p = localPlatform();
  if (p === 'android' || p === 'ios' || native()?.platform === 'android') return true;
  // 그 밖(터치 노트북 등)은 '주' 포인터가 손가락일 때만
  return matchMedia('(pointer: coarse)').matches;
}

/** 지금 페이지가 에이전트/윈도우 앱처럼 같은 출처 /api 를 가질 수 있는 http(s) 출처인가. */
export function sameOriginUsable(): boolean {
  if (location.protocol !== 'http:' && location.protocol !== 'https:') return false;
  // 안드로이드 WebViewAssetLoader 가상 도메인에는 /api 가 없다
  if (location.hostname === 'appassets.androidplatform.net') return false;
  return true;
}
