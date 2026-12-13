// 사용자 설정 (localStorage) + 설정 패널 UI.
import { h } from './dom';
import { isMac, isTouchPrimary } from './env';
import { serverSettingsRows } from './server';

export interface Settings {
  /** 맥 Cmd → 원격 Ctrl. auto = 로컬이 맥이고 원격이 윈도우일 때 켬 */
  cmdToCtrl: 'auto' | 'on' | 'off';
  /** 오른쪽 Cmd → 한/영(Lang1) */
  rightCmdHangul: boolean;
  /** CapsLock → 한/영(Lang1) */
  capsHangul: boolean;
  /** 원격 ↔ 로컬 클립보드 자동 동기화 */
  clipboardSync: boolean;
  /** 터치: 트랙패드(상대 이동) / 직접 터치 */
  touchMode: 'trackpad' | 'direct';
  /** 트랙패드 속도 배율 */
  trackpadSpeed: number;
  /** 화면 맞춤 / 원본 크기 */
  fitMode: 'fit' | 'original';
  /** 통계 표시 */
  showStats: boolean;
  /** 터치 컨트롤(특수키 줄 등) 표시. auto = 터치 기기에서만 */
  touchUi: 'auto' | 'on' | 'off';
  /** (media) 원격 소리 듣기 (연결하면 바로 켬) */
  audioOn: boolean;
  /** (media) 원격 소리 볼륨 0~100 */
  audioVolume: number;
}

const KEY = 'taildesk.settings';

const DEFAULTS: Settings = {
  cmdToCtrl: 'auto',
  rightCmdHangul: true,
  capsHangul: false,
  clipboardSync: true,
  touchMode: 'trackpad',
  trackpadSpeed: 1.6,
  fitMode: 'fit',
  showStats: false,
  touchUi: 'auto',
  audioOn: true,
  audioVolume: 100,
};

let cache: Settings | null = null;
const listeners = new Set<(s: Settings) => void>();

export function settings(): Settings {
  if (cache) return cache;
  let stored: Partial<Settings> = {};
  try {
    stored = JSON.parse(localStorage.getItem(KEY) || '{}') as Partial<Settings>;
  } catch {
    stored = {};
  }
  cache = { ...DEFAULTS, ...stored };
  return cache;
}

export function updateSettings(patch: Partial<Settings>): void {
  cache = { ...settings(), ...patch };
  try {
    localStorage.setItem(KEY, JSON.stringify(cache));
  } catch {
    /* 저장 불가 */
  }
  for (const l of listeners) l(cache);
}

export function onSettings(fn: (s: Settings) => void): () => void {
  listeners.add(fn);
  return () => listeners.delete(fn);
}

/** 지금 원격 OS 기준으로 Cmd→Ctrl 이 켜져 있나 */
export function cmdToCtrlActive(remoteOs: string): boolean {
  const v = settings().cmdToCtrl;
  if (v === 'on') return true;
  if (v === 'off') return false;
  return isMac() && remoteOs !== 'macos';
}

export function touchUiActive(): boolean {
  const v = settings().touchUi;
  if (v === 'on') return true;
  if (v === 'off') return false;
  return isTouchPrimary();
}

// ── 설정 패널 ───────────────────────────────────────────────

function row(label: string, desc: string, control: HTMLElement): HTMLElement {
  return h('label.set-row', null, h('div.set-text', null, h('div.set-label', null, label), desc && h('div.set-desc', null, desc)), control);
}

function toggle(get: () => boolean, set: (v: boolean) => void): HTMLElement {
  const input = h('input', { type: 'checkbox', class: 'switch' }) as HTMLInputElement;
  input.checked = get();
  input.addEventListener('change', () => set(input.checked));
  return input;
}

function range(get: () => number, set: (v: number) => void, label: string): HTMLElement {
  const el = h('input.range', { type: 'range', min: '0', max: '100', step: '1', 'aria-label': label }) as HTMLInputElement;
  el.value = String(get());
  el.addEventListener('input', () => set(Number(el.value)));
  return el;
}

function select<T extends string>(get: () => T, set: (v: T) => void, opts: [T, string][]): HTMLElement {
  const el = h('select.select', null, ...opts.map(([v, l]) => h('option', { value: v }, l))) as HTMLSelectElement;
  el.value = get();
  el.addEventListener('change', () => set(el.value as T));
  return el;
}

/** 설정 패널 본문. remoteOs 를 주면 '지금 적용됨' 표시 */
export function settingsPanel(remoteOs?: string): HTMLElement {
  const s = settings();
  const macNote = isMac() ? '' : ' (맥에서만 의미 있음)';
  const status = h('div.set-note');
  const refreshNote = () => {
    if (remoteOs === undefined) {
      status.textContent = '';
      return;
    }
    status.textContent = `지금 연결: Cmd→Ctrl ${cmdToCtrlActive(remoteOs) ? '켜짐' : '꺼짐'}`;
  };
  refreshNote();
  return h(
    'div.settings',
    null,
    h('div.set-group', null, '키보드'),
    row(
      'Cmd → Ctrl',
      `맥의 Cmd 키를 원격 Ctrl 로 보냅니다${macNote}. 자동 = 원격이 윈도우일 때만.`,
      select<Settings['cmdToCtrl']>(
        () => s.cmdToCtrl,
        (v) => {
          updateSettings({ cmdToCtrl: v });
          refreshNote();
        },
        [
          ['auto', '자동'],
          ['on', '항상'],
          ['off', '끔'],
        ],
      ),
    ),
    row(
      '오른쪽 Cmd → 한/영',
      `오른쪽 Cmd 를 한/영 키(Lang1)로 보냅니다${macNote}.`,
      toggle(
        () => s.rightCmdHangul,
        (v) => updateSettings({ rightCmdHangul: v }),
      ),
    ),
    row(
      'CapsLock → 한/영',
      'CapsLock 을 한/영 키(Lang1)로 보냅니다.',
      toggle(
        () => s.capsHangul,
        (v) => updateSettings({ capsHangul: v }),
      ),
    ),
    status,
    h('div.set-group', null, '클립보드'),
    row(
      '클립보드 자동 동기화',
      '원격에서 복사하면 이 기기에도, 여기서 붙여넣으면 원격에도 들어갑니다.',
      toggle(
        () => s.clipboardSync,
        (v) => updateSettings({ clipboardSync: v }),
      ),
    ),
    h('div.set-group', null, '소리'),
    row(
      '원격 소리 듣기',
      '연결하면 원격 PC 의 소리를 들려줍니다. 도구 막대의 스피커 버튼으로도 켜고 끌 수 있습니다.',
      toggle(
        () => s.audioOn,
        (v) => updateSettings({ audioOn: v }),
      ),
    ),
    row(
      '볼륨',
      'iPhone·iPad 는 기기 음량 버튼으로 조절합니다.',
      range(
        () => s.audioVolume,
        (v) => updateSettings({ audioVolume: v }),
        '원격 소리 볼륨',
      ),
    ),
    h('div.set-group', null, '터치'),
    row(
      '터치 조작 방식',
      '트랙패드: 손가락으로 커서를 밀어 움직임. 직접 터치: 누른 곳을 클릭.',
      select<Settings['touchMode']>(
        () => s.touchMode,
        (v) => updateSettings({ touchMode: v }),
        [
          ['trackpad', '트랙패드'],
          ['direct', '직접 터치'],
        ],
      ),
    ),
    row(
      '트랙패드 속도',
      '',
      select<string>(
        () => String(s.trackpadSpeed),
        (v) => updateSettings({ trackpadSpeed: Number(v) }),
        [
          ['1', '느리게'],
          ['1.6', '보통'],
          ['2.4', '빠르게'],
          ['3.2', '아주 빠르게'],
        ],
      ),
    ),
    row(
      '터치 도구(특수키 줄)',
      '자동 = 터치 기기에서만 보임',
      select<Settings['touchUi']>(
        () => s.touchUi,
        (v) => updateSettings({ touchUi: v }),
        [
          ['auto', '자동'],
          ['on', '항상'],
          ['off', '끔'],
        ],
      ),
    ),
    ...serverSettingsRows(),
  );
}
