// 뷰어 도구 막대 (상단 가운데, 자동 숨김) + 패널(화면·클립보드·파일·특수키·품질·세션·원격 동작).
// 터치 화면(폰·태블릿)에선 상단 막대 대신 늘 보이는 둥근 메뉴 버튼(끌어서 옮길 수 있음) → 아래에서 올라오는 메뉴.
// 에이전트가 features 를 알려 주면 파일 버튼은 원격 파일 관리자를, 채팅·원격 동작 버튼은 그 기능을 연다.
import { confirmButton, sessionLabel } from '../dashboard';
import { copyText, h, sinceText, svg, toast } from '../dom';
import { native } from '../env';
import { I } from '../icons';
import { settings, updateSettings } from '../settings';
import { volumeSupported } from './audio';
import { canReadImageClipboard, canWriteImageClipboard } from './clipimage';
import { ask } from './dialog';
import { uploadText } from './files';
import { recordingSupported } from './recorder';
import type { Quality, Viewer } from './viewer';

type PanelKind = 'displays' | 'clipboard' | 'files' | 'keys' | 'quality' | 'sessions' | 'actions';

interface Preset {
  id: string;
  label: string;
  desc: string;
  q: Quality;
}

// '자동' = 자동 화질(에이전트가 RTCP 손실·지연을 보고 비트레이트·fps 를 조절), 값은 상한.
// 나머지는 고정값 (auto:false).
const PRESETS: Preset[] = [
  { id: 'auto', label: '자동 (기본)', desc: '네트워크에 맞춰 조절 · 최대 12 Mbps · 60fps · 원본 해상도', q: { maxBitrate: 12_000_000, maxFps: 60, scale: 1, auto: true } },
  { id: 'high', label: '고화질', desc: '16 Mbps · 60fps · 원본 해상도 — 빠른 네트워크', q: { maxBitrate: 16_000_000, maxFps: 60, scale: 1, auto: false } },
  { id: 'normal', label: '보통', desc: '4 Mbps · 30fps · 75% 해상도', q: { maxBitrate: 4_000_000, maxFps: 30, scale: 0.75, auto: false } },
  { id: 'low', label: '저대역', desc: '1 Mbps · 15fps · 50% 해상도 — 모바일 데이터', q: { maxBitrate: 1_000_000, maxFps: 15, scale: 0.5, auto: false } },
];

/** 지금 적용된 값에 맞는 프리셋 (자동이면 상한과 상관없이 '자동') */
function presetOf(q: Quality | null): string | undefined {
  if (!q) return undefined;
  if (q.auto) return 'auto';
  return PRESETS.find((p) => !p.q.auto && p.q.maxBitrate === q.maxBitrate && p.q.maxFps === q.maxFps && Math.abs(p.q.scale - q.scale) < 0.01)?.id;
}
/** 터치 메뉴(아래 시트)에 보일 항목: 도구 막대 버튼 id 와 이름 */
const SHEET_ITEMS: [string, string][] = [
  ['kbd', '키보드'],
  ['softbar', '특수키 줄'],
  ['keys', '단축키'],
  ['touchMode', '터치 방식'],
  ['viewOnly', '보기 전용'],
  ['displays', '화면 선택'],
  ['zoom', '확대 해제'],
  ['clipboard', '클립보드'],
  ['audio', '소리'],
  ['files', '파일'],
  ['chat', '채팅'],
  ['record', '녹화'],
  ['actions', '원격 동작'],
  ['quality', '화질'],
  ['sessions', '접속 세션'],
  ['stats', '통계'],
  ['settings', '설정'],
  ['fullscreen', '전체 화면'],
];
const FAB_KEY = 'taildesk.fab';

interface KeyItem {
  label: string;
  hint?: string;
  run: (v: Viewer) => void;
}

const WIN_KEYS: KeyItem[] = [
  { label: 'Ctrl+Alt+Del', hint: '보안 화면·잠금 해제', run: (v) => v.sas() },
  { label: 'Win', hint: '시작 메뉴', run: (v) => v.combo(['MetaLeft']) },
  { label: 'Alt+Tab', hint: '창 전환', run: (v) => v.combo(['AltLeft', 'Tab']) },
  { label: 'Alt+F4', hint: '창 닫기', run: (v) => v.combo(['AltLeft', 'F4']) },
  { label: 'Win+R', hint: '실행', run: (v) => v.combo(['MetaLeft', 'KeyR']) },
  { label: 'Win+D', hint: '바탕 화면', run: (v) => v.combo(['MetaLeft', 'KeyD']) },
  { label: 'Win+E', hint: '탐색기', run: (v) => v.combo(['MetaLeft', 'KeyE']) },
  { label: 'Win+L', hint: '잠금', run: (v) => v.combo(['MetaLeft', 'KeyL']) },
  { label: 'Ctrl+Shift+Esc', hint: '작업 관리자', run: (v) => v.combo(['ControlLeft', 'ShiftLeft', 'Escape']) },
  { label: 'PrtSc', hint: '화면 캡처', run: (v) => v.combo(['PrintScreen']) },
  { label: 'Win+Shift+S', hint: '영역 캡처', run: (v) => v.combo(['MetaLeft', 'ShiftLeft', 'KeyS']) },
  { label: '한/영', hint: 'Lang1', run: (v) => v.combo(['Lang1']) },
  { label: '한자', hint: 'Lang2', run: (v) => v.combo(['Lang2']) },
  { label: 'Esc', run: (v) => v.combo(['Escape']) },
  { label: 'F11', hint: '전체 화면', run: (v) => v.combo(['F11']) },
];

const MAC_KEYS: KeyItem[] = [
  { label: 'Cmd+Tab', hint: '앱 전환', run: (v) => v.combo(['MetaLeft', 'Tab']) },
  { label: 'Cmd+Space', hint: 'Spotlight', run: (v) => v.combo(['MetaLeft', 'Space']) },
  { label: 'Cmd+Q', hint: '앱 종료', run: (v) => v.combo(['MetaLeft', 'KeyQ']) },
  { label: 'Cmd+W', hint: '창 닫기', run: (v) => v.combo(['MetaLeft', 'KeyW']) },
  { label: 'Ctrl+↑', hint: 'Mission Control', run: (v) => v.combo(['ControlLeft', 'ArrowUp']) },
  { label: 'Cmd+Shift+3', hint: '화면 캡처', run: (v) => v.combo(['MetaLeft', 'ShiftLeft', 'Digit3']) },
  { label: 'Cmd+Shift+4', hint: '영역 캡처', run: (v) => v.combo(['MetaLeft', 'ShiftLeft', 'Digit4']) },
  { label: 'Ctrl+Cmd+Q', hint: '화면 잠금', run: (v) => v.combo(['ControlLeft', 'MetaLeft', 'KeyQ']) },
  { label: '한/영', hint: 'Lang1', run: (v) => v.combo(['Lang1']) },
  { label: 'Esc', run: (v) => v.combo(['Escape']) },
];

export class Toolbar {
  private wrap: HTMLElement;
  private bar: HTMLElement;
  private panel: HTMLElement;
  private handle: HTMLElement;
  private open: PanelKind | null = null;
  private shown = true;
  private pinned = false;
  private hideTimer = 0;
  private btn: Record<string, HTMLButtonElement> = {};
  private title: HTMLElement;
  private dot: HTMLElement;
  private rttEl: HTMLElement;
  private fileInput: HTMLInputElement;
  /** (media) 소리 볼륨 (데스크톱 도구 막대에만) */
  private vol: HTMLInputElement;
  private imageInput: HTMLInputElement;
  private cleanups: (() => void)[] = [];
  private panelSig = '';
  private fab: HTMLButtonElement;
  private sheet: HTMLElement;
  private sheetGrid: HTMLElement;
  private sheetHead: HTMLElement;

  constructor(private v: Viewer) {
    this.dot = h('span.dot');
    this.title = h('span.tb-name');
    this.rttEl = h('span.tb-rtt');
    const b = (id: string, icon: string, label: string, run: () => void) => {
      const el = h('button.tb-btn', { type: 'button', title: label, 'aria-label': label, 'data-id': id }, svg(icon)) as HTMLButtonElement;
      el.addEventListener('click', (e) => {
        e.stopPropagation();
        run();
        this.poke();
        // 패널을 연 경우가 아니면 키보드를 다시 원격 화면으로
        if (!this.open) v.focusStage();
      });
      this.btn[id] = el;
      return el;
    };
    this.fileInput = h('input', { type: 'file', multiple: true, hidden: true }) as HTMLInputElement;
    this.fileInput.addEventListener('change', () => {
      const files = Array.from(this.fileInput.files || []);
      this.fileInput.value = '';
      if (files.length) {
        v.files.add(files);
        this.openPanel('files');
      }
    });

    // (media) 볼륨: 끌어도 화면 입력·도구 막대 숨김이 일어나지 않게
    this.vol = h('input.tb-vol', { type: 'range', min: '0', max: '100', step: '1', title: '볼륨', 'aria-label': '원격 소리 볼륨' }) as HTMLInputElement;
    this.vol.value = String(settings().audioVolume);
    this.vol.addEventListener('pointerdown', (e) => e.stopPropagation());
    this.vol.addEventListener('input', () => {
      updateSettings({ audioVolume: Number(this.vol.value) });
      this.poke();
    });
    this.vol.addEventListener('change', () => v.focusStage());
    this.imageInput = h('input', { type: 'file', accept: 'image/*', hidden: true }) as HTMLInputElement;
    this.imageInput.addEventListener('change', () => {
      const f = this.imageInput.files?.[0];
      this.imageInput.value = '';
      if (f) void v.clipImages.send(f);
    });

    const sep = () => h('span.tb-sep');
    this.bar = h(
      'div.toolbar',
      { role: 'toolbar', 'aria-label': '원격 제어 도구' },
      b('back', I.chevronLeft, '대시보드로', () => v.disconnect()),
      h('div.tb-host', { title: '연결 상태' }, this.dot, this.title, this.rttEl),
      sep(),
      b('displays', I.display, '화면 선택', () => this.togglePanel('displays')),
      b('fit', I.fit, '화면 맞춤 / 원본 크기', () => v.setFitMode(settings().fitMode === 'fit' ? 'original' : 'fit')),
      b('zoom', I.zoomOut, '확대 해제', () => v.resetZoom()),
      b('viewOnly', I.eye, '보기 전용 켜기/끄기', () => v.setViewOnly(!v.viewOnly)),
      sep(),
      b('clipboard', I.clipboard, '클립보드', () => this.togglePanel('clipboard')),
      b('files', I.upload, '파일 보내기', () => {
        if (v.features.has('fs')) {
          if (this.open) this.closePanel();
          // 좁은 화면에선 옆 패널을 하나만
          if (!v.fileman.shown && v.chat.shown && !wideEnough()) v.chat.hide();
          v.fileman.toggle();
        } else this.togglePanel('files');
      }),
      b('chat', I.chat, '채팅', () => {
        if (this.open) this.closePanel();
        if (!v.chat.shown && v.fileman.shown && !wideEnough()) v.fileman.hide();
        v.chat.toggle();
      }),
      b('keys', I.command, '특수 키 보내기', () => this.togglePanel('keys')),
      b('kbd', I.keyboard, '키보드', () => v.softkeys.toggleKeyboard()),
      b('softbar', I.more, '특수키 줄 보이기/숨기기', () => v.softkeys.toggleBar()),
      b('touchMode', I.trackpad, '터치 방식: 트랙패드/직접 터치', () => {
        const next = settings().touchMode === 'trackpad' ? 'direct' : 'trackpad';
        updateSettings({ touchMode: next });
        toast(next === 'trackpad' ? '트랙패드 모드: 손가락으로 커서를 밀어 움직이고, 탭하면 클릭' : '직접 터치 모드: 누른 곳을 바로 클릭', { ms: 2500 });
      }),
      sep(),
      b('audio', I.volume, '소리 켜기/끄기', () => v.setAudio(!v.audioUi().on)),
      this.vol,
      b('record', I.record, '녹화', () => {
        if (v.recorder.active) v.recorder.stop();
        else void v.recorder.start();
      }),
      b('actions', I.zap, '원격 동작 (잠그기·입력 차단·재시작)', () => this.togglePanel('actions')),
      sep(),
      b('quality', I.gauge, '화질', () => this.togglePanel('quality')),
      b('sessions', I.users, '이 PC 에 연결된 세션', () => this.togglePanel('sessions')),
      b('stats', I.activity, '통계', () => updateSettings({ showStats: !settings().showStats })),
      b('settings', I.settings, '설정', () => v.showSettings()),
      b('fullscreen', I.fullscreen, '전체 화면', () => this.toggleFullscreen()),
      b('pin', I.pin, '도구 막대 고정', () => {
        this.pinned = !this.pinned;
        this.update();
      }),
      sep(),
      b('disconnect', I.power, '연결 끊기', () => v.disconnect()),
    );
    this.btn.sessions.appendChild(h('span.tb-count'));
    this.btn.clipboard.appendChild(h('span.tb-dot'));
    this.btn.files.appendChild(h('span.tb-count'));
    this.btn.chat.appendChild(h('span.tb-count'));

    this.handle = h('button.tb-handle', { type: 'button', 'aria-label': '도구 막대 열기', title: '도구 막대' }, svg(I.chevronDown));
    this.handle.addEventListener('click', (e) => {
      e.stopPropagation();
      this.show();
    });
    this.handle.addEventListener('pointerenter', (e) => {
      if (e.pointerType === 'mouse') this.show();
    });
    this.panel = h('div.panel', { hidden: true });
    this.panel.addEventListener('pointerdown', (e) => e.stopPropagation());
    this.wrap = h('div.tb-wrap', null, this.bar, this.handle);
    this.wrap.addEventListener('pointerenter', () => clearTimeout(this.hideTimer));
    this.wrap.addEventListener('pointerleave', (e) => {
      if (e.pointerType === 'mouse') this.scheduleHide(1200);
    });
    // 터치 화면: 늘 보이는 메뉴 버튼 + 아래 시트
    this.fab = h('button.tb-fab', { type: 'button', 'aria-label': '메뉴 열기', title: '메뉴' }, svg(I.menu), h('span.tb-fab-dot', { hidden: true })) as HTMLButtonElement;
    this.setupFab();
    this.sheetHead = h('div.sheet-head');
    this.sheetGrid = h('div.sheet-grid');
    const sheetBox = h(
      'div.sheet-box',
      { role: 'dialog', 'aria-label': '원격 제어 메뉴' },
      h('div.sheet-grip'),
      this.sheetHead,
      this.sheetGrid,
      h(
        'button.sheet-disconnect',
        {
          type: 'button',
          onclick: () => {
            this.closeSheet();
            v.disconnect();
          },
        },
        svg(I.power),
        '연결 끊기',
      ),
    );
    this.sheet = h('div.sheet', { hidden: true }, sheetBox);
    this.sheet.addEventListener('pointerdown', (e) => {
      e.stopPropagation();
      if (e.target === this.sheet) this.closeSheet();
    });
    v.el.append(this.wrap, this.panel, this.fileInput, this.imageInput, this.fab, this.sheet);

    // 화면 위쪽 가장자리로 마우스를 올리면 나타남
    const onMove = (e: PointerEvent) => {
      if (e.pointerType !== 'mouse') return;
      const r = v.el.getBoundingClientRect();
      if (e.clientY - r.top < 8 && Math.abs(e.clientX - (r.left + r.width / 2)) < r.width * 0.35) this.show();
    };
    window.addEventListener('pointermove', onMove);
    this.cleanups.push(() => window.removeEventListener('pointermove', onMove));
    // 화면을 누르면 패널 닫기
    const onStageDown = () => {
      if (!this.sheet.hidden) this.closeSheet();
      if (this.open) this.closePanel();
      if (!this.pinned) this.scheduleHide(v.touchUi ? 0 : 400);
    };
    v.stage.addEventListener('pointerdown', onStageDown);
    this.cleanups.push(() => v.stage.removeEventListener('pointerdown', onStageDown));
    const onKey = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && this.open && this.panel.contains(document.activeElement)) {
        e.preventDefault();
        this.closePanel();
      }
    };
    window.addEventListener('keydown', onKey, true);
    this.cleanups.push(() => window.removeEventListener('keydown', onKey, true));
    const offFiles = v.files.onChange(() => {
      if (this.open === 'files') this.renderPanel();
    });
    this.cleanups.push(offFiles);
    let countTimer = 0;
    this.cleanups.push(
      v.fs.onChange(() => {
        if (countTimer) return;
        countTimer = window.setTimeout(() => {
          countTimer = 0;
          this.updateFileCount();
        }, 200);
      }),
    );

    // 처음엔 잠깐 보여 줘서 위치를 알게 함
    this.update();
    this.scheduleHide(3500);
  }

  /** 메뉴 버튼: 탭하면 시트, 끌면 위치 이동(가장자리에 붙고 저장) */
  private setupFab(): void {
    const fab = this.fab;
    // x·y = 0~1 비율 (버튼이 화면 밖으로 나가지 않게 가장자리 6px 안쪽에서)
    const place = (xr: number, yr: number) => {
      const x = Math.min(1, Math.max(0, xr));
      const y = Math.min(1, Math.max(0, yr));
      fab.style.left = `calc((100% - 64px) * ${x} + 6px)`;
      fab.style.top = `calc((100% - 64px - var(--softbar-h) - var(--kb-offset)) * ${y} + 6px)`;
    };
    const ratio = (e: PointerEvent) => {
      const r = this.v.el.getBoundingClientRect();
      return { x: (e.clientX - r.left - 32) / Math.max(1, r.width - 64), y: (e.clientY - r.top - 32) / Math.max(1, r.height - 64) };
    };
    try {
      const p = JSON.parse(localStorage.getItem(FAB_KEY) || 'null');
      if (p && typeof p.x === 'number' && typeof p.y === 'number') place(p.x, p.y);
      else place(1, 0.3);
    } catch {
      place(1, 0.3);
    }
    let start: { x: number; y: number; id: number } | null = null;
    let dragged = false;
    fab.addEventListener('pointerdown', (e) => {
      e.stopPropagation();
      e.preventDefault();
      start = { x: e.clientX, y: e.clientY, id: e.pointerId };
      dragged = false;
      try {
        fab.setPointerCapture(e.pointerId);
      } catch {
        /* 무시 */
      }
      fab.classList.add('held');
    });
    fab.addEventListener('pointermove', (e) => {
      if (!start || e.pointerId !== start.id) return;
      if (!dragged && Math.hypot(e.clientX - start.x, e.clientY - start.y) < 10) return;
      dragged = true;
      const p = ratio(e);
      place(p.x, p.y);
    });
    const end = (e: PointerEvent, cancel: boolean) => {
      if (!start || e.pointerId !== start.id) return;
      start = null;
      fab.classList.remove('held');
      if (dragged) {
        // 가까운 왼쪽/오른쪽 가장자리에 붙임
        const p = ratio(e);
        const x = p.x < 0.5 ? 0 : 1;
        const y = Math.min(1, Math.max(0, p.y));
        place(x, y);
        try {
          localStorage.setItem(FAB_KEY, JSON.stringify({ x, y }));
        } catch {
          /* 무시 */
        }
      } else if (!cancel) this.toggleSheet();
    };
    fab.addEventListener('pointerup', (e) => end(e, false));
    fab.addEventListener('pointercancel', (e) => end(e, true));
    fab.addEventListener('click', (e) => {
      e.stopPropagation();
      // 키보드(접근성)로 누른 경우 — 포인터로 누른 건 pointerup 에서 처리
      if ((e as PointerEvent).pointerType === '' || e.detail === 0) this.toggleSheet();
    });
  }

  private toggleSheet(): void {
    if (this.sheet.hidden) this.openSheet();
    else this.closeSheet();
  }

  private openSheet(): void {
    if (this.open) this.closePanel();
    this.renderSheet();
    this.sheet.hidden = false;
    this.fab.classList.add('active');
  }

  closeSheet(): void {
    if (this.sheet.hidden) return;
    this.sheet.hidden = true;
    this.fab.classList.remove('active');
  }

  /** 시트 내용: 도구 막대 버튼의 지금 상태(아이콘·켜짐·숨김·배지)를 그대로 옮김 */
  private renderSheet(): void {
    const v = this.v;
    const s = v.session.status;
    const rtt = s === 'connected' && v.stats.rtt ? ` · ${Math.round(v.stats.rtt)}ms` : '';
    const state = s === 'connected' ? (v.viewOnly ? '보기 전용' : '조작 중') : s === 'kicked' ? '끊김' : '연결 중';
    this.sheetHead.replaceChildren(
      h('span', { class: `dot ${s === 'connected' ? 'on' : s === 'kicked' ? 'bad' : 'wait'}` }),
      h('span.sheet-host', null, v.hostInfo?.name || v.key),
      h('span.sheet-state', null, state + rtt),
      h(
        'button.sheet-close',
        {
          type: 'button',
          'aria-label': '메뉴 닫기',
          onclick: () => this.closeSheet(),
        },
        svg(I.x),
      ),
    );
    const label = (id: string, base: string): string => {
      switch (id) {
        case 'viewOnly':
          return v.viewOnly ? '조작하기' : '보기 전용';
        case 'touchMode':
          return settings().touchMode === 'trackpad' ? '트랙패드 모드' : '직접 터치 모드';
        case 'record':
          return v.recorder.active ? `녹화 중지 ${v.recorder.elapsedText()}` : '녹화';
        case 'audio': {
          const au = v.audioUi();
          return !au.available ? '소리 없음' : au.blocked ? '소리 재생 허용' : au.on ? '소리 끄기' : '소리 켜기';
        }
        case 'softbar':
          return v.softkeys?.barShown ? '특수키 줄 숨김' : '특수키 줄';
        case 'kbd':
          return v.softkeys?.imeFocused() ? '키보드 닫기' : '키보드';
        case 'fullscreen':
          return document.fullscreenElement ? '전체 화면 끝' : base;
        default:
          return base;
      }
    };
    const items: HTMLElement[] = [];
    for (const [id, base] of SHEET_ITEMS) {
      const src = this.btn[id];
      if (!src) continue;
      // 터치에서도 의미 있는 항목만 (touch 전용 버튼은 데스크톱 막대에선 숨겨져 있어도 시트엔 보임)
      const touchOnly = id === 'kbd' || id === 'softbar' || id === 'touchMode';
      if (src.hidden && !touchOnly) continue;
      const icon = src.querySelector('svg')?.cloneNode(true) ?? svg(I.more);
      const badgeSrc = src.querySelector('.tb-count, .tb-dot') as HTMLElement | null;
      const badge = badgeSrc && !badgeSrc.hidden ? h('span.sheet-badge', null, badgeSrc.textContent || '') : null;
      const item = h(
        'button.sheet-item',
        { type: 'button', 'data-id': id, disabled: src.disabled },
        h('span.sheet-ic', null, icon, badge),
        h('span.sheet-label', null, label(id, base)),
      ) as HTMLButtonElement;
      item.classList.toggle('on', src.classList.contains('on') || src.classList.contains('active') || src.classList.contains('rec-on'));
      item.classList.toggle('alert', src.classList.contains('alert'));
      // 키보드는 이 탭 안에서 입력칸에 포커스를 줘야 뜬다 → 포커스를 뺏지 않게 pointerdown 기본 동작 막기
      item.addEventListener('pointerdown', (e) => e.preventDefault());
      item.addEventListener('click', (e) => {
        e.stopPropagation();
        this.closeSheet();
        src.click();
      });
      items.push(item);
    }
    this.sheetGrid.replaceChildren(...items);
  }

  destroy(): void {
    clearTimeout(this.hideTimer);
    for (const c of this.cleanups) c();
  }

  private show(): void {
    this.shown = true;
    this.wrap.classList.add('open');
    clearTimeout(this.hideTimer);
    if (this.v.touchUi) this.scheduleHide(5000);
  }

  /** 버튼을 눌렀을 때: 열린 채로 유지하다 나중에 숨김 */
  private poke(): void {
    clearTimeout(this.hideTimer);
    if (this.v.touchUi && !this.open) this.scheduleHide(5000);
  }

  private scheduleHide(ms: number): void {
    clearTimeout(this.hideTimer);
    this.hideTimer = window.setTimeout(() => {
      if (this.pinned || this.open) return;
      if (!this.v.touchUi && this.wrap.matches(':hover')) return;
      this.shown = false;
      this.wrap.classList.remove('open');
    }, ms);
  }

  private togglePanel(k: PanelKind): void {
    if (this.open === k) this.closePanel();
    else this.openPanel(k);
  }

  openPanel(k: PanelKind): void {
    this.open = k;
    this.show();
    clearTimeout(this.hideTimer);
    this.renderPanel();
    this.panel.hidden = false;
    this.update();
  }

  closePanel(): void {
    this.open = null;
    this.panel.hidden = true;
    this.update();
    this.v.focusStage();
    if (!this.pinned) this.scheduleHide(this.v.touchUi ? 2500 : 1500);
  }

  private async toggleFullscreen(): Promise<void> {
    try {
      if (document.fullscreenElement) await document.exitFullscreen();
      else await document.documentElement.requestFullscreen({ navigationUI: 'hide' });
    } catch {
      toast('이 환경에서는 전체 화면을 쓸 수 없습니다', { level: 'warn' });
    }
    this.v.focusStage();
  }

  /** ping 결과만 갱신 (2초마다) */
  updateRtt(): void {
    if (this.v.session.status === 'connected') this.rttEl.textContent = this.v.stats.rtt ? `${Math.round(this.v.stats.rtt)}ms` : '';
  }

  /** 상태가 바뀔 때마다 호출 */
  update(): void {
    const v = this.v;
    const s = v.session.status;
    this.dot.className = `dot ${s === 'connected' ? 'on' : s === 'kicked' ? 'bad' : 'wait'}`;
    this.title.textContent = v.hostInfo?.name || v.key;
    this.rttEl.textContent = s === 'connected' && v.stats.rtt ? `${Math.round(v.stats.rtt)}ms` : s === 'connected' ? '' : s === 'kicked' ? '끊김' : '연결 중';
    const b = this.btn;
    b.displays.hidden = v.displays.length < 2;
    b.fit.hidden = v.touchUi;
    const fit = settings().fitMode === 'fit';
    setIcon(b.fit, fit ? I.actual : I.fit);
    b.fit.title = fit ? '원본 크기(100%)로 보기 — 가장자리로 마우스를 대면 스크롤' : '창에 맞추기';
    b.zoom.hidden = v.zoom <= 1;
    setIcon(b.viewOnly, v.viewOnly ? I.eyeOff : I.eye);
    b.viewOnly.classList.toggle('on', v.viewOnly);
    b.viewOnly.title = v.viewOnly ? '보기 전용 끄기 (조작하기)' : '보기 전용으로 전환';
    b.kbd.hidden = !v.touchUi;
    b.kbd.classList.toggle('on', v.softkeys?.imeFocused() ?? false);
    b.softbar.hidden = !v.touchUi;
    b.softbar.classList.toggle('on', v.softkeys?.barShown ?? false);
    b.touchMode.hidden = !v.touchUi;
    setIcon(b.touchMode, settings().touchMode === 'trackpad' ? I.trackpad : I.touch);
    b.touchMode.title = settings().touchMode === 'trackpad' ? '지금: 트랙패드 모드 (누르면 직접 터치로)' : '지금: 직접 터치 모드 (누르면 트랙패드로)';
    b.stats.classList.toggle('on', settings().showStats);
    // (media) 소리: 원격이 못 보내면 흐리게(툴팁에 이유), 브라우저가 막았으면 경고색
    const au = v.audioUi();
    b.audio.hidden = !au.shown;
    setIcon(b.audio, au.on ? I.volume : I.volumeOff);
    b.audio.classList.toggle('on', au.on && !au.blocked);
    b.audio.classList.toggle('alert', au.blocked);
    b.audio.classList.toggle('dis', !au.available);
    b.audio.setAttribute('aria-disabled', String(!au.available));
    b.audio.setAttribute('aria-pressed', String(au.on));
    b.audio.title = au.why;
    b.audio.setAttribute('aria-label', au.why);
    this.vol.hidden = !au.shown || !au.available || v.touchUi || !volumeSupported();
    this.vol.classList.toggle('off', !au.on);
    if (document.activeElement !== this.vol) this.vol.value = String(settings().audioVolume);
    b.pin.classList.toggle('on', this.pinned);
    setIcon(b.fullscreen, document.fullscreenElement ? I.exitFullscreen : I.fullscreen);
    b.fullscreen.hidden = !document.fullscreenEnabled;
    const others = v.sessions.filter((x) => x.id !== v.selfId).length;
    const cnt = b.sessions.querySelector('.tb-count') as HTMLElement | null;
    if (cnt) {
      cnt.textContent = others ? String(others + 1) : '';
      cnt.hidden = !others;
    }
    b.sessions.classList.toggle('alert', others > 0);
    const clipDot = b.clipboard.querySelector('.tb-dot') as HTMLElement | null;
    if (clipDot) clipDot.hidden = !v.remoteClipUnread && !v.clipImages.unread;
    this.updateFileCount();
    const fsOn = v.features.has('fs');
    for (const k of ['displays', 'clipboard', 'files', 'keys', 'quality', 'sessions', 'actions'] as PanelKind[]) b[k].classList.toggle('active', this.open === k);
    // 원격 파일 관리자: 보기 전용이어도 목록·내려받기는 됨
    b.files.disabled = fsOn ? false : v.viewOnly;
    b.files.classList.toggle('active', fsOn ? v.fileman.shown : this.open === 'files');
    b.files.title = fsOn ? '원격 파일 (탐색·내려받기·올리기)' : '파일 보내기';
    setIcon(b.files, fsOn ? I.folderOpen : I.upload);
    b.keys.disabled = v.viewOnly;
    b.chat.hidden = !v.features.has('chat');
    b.chat.classList.toggle('active', v.chat.shown);
    const cc = b.chat.querySelector('.tb-count') as HTMLElement | null;
    if (cc) {
      cc.textContent = v.chat.unread ? String(Math.min(99, v.chat.unread)) : '';
      cc.hidden = !v.chat.unread;
    }
    b.record.hidden = !recordingSupported();
    b.record.classList.toggle('rec-on', v.recorder.active);
    b.record.title = v.recorder.active ? `녹화 멈추고 저장 (${v.recorder.elapsedText()})` : '이 화면 녹화하기';
    setIcon(b.record, v.recorder.active ? I.stop : I.record);
    b.actions.hidden = !v.features.has('actions');
    b.actions.disabled = v.viewOnly;
    b.actions.classList.toggle('alert', !!v.inputBlocked);
    this.wrap.classList.toggle('open', this.shown || !!this.open || this.pinned);
    this.fab.hidden = !v.touchUi;
    if (!v.touchUi) this.closeSheet();
    const fabDot = this.fab.querySelector('.tb-fab-dot') as HTMLElement | null;
    if (fabDot) fabDot.hidden = !(v.chat.unread || others > 0 || v.remoteClipUnread || v.clipImages.unread);
    if (!this.sheet.hidden) this.renderSheet();
    if (this.open && this.open !== 'files' && this.open !== 'clipboard') {
      // 내용이 바뀐 경우에만 다시 그림 (끊기 버튼의 '정말?' 상태 유지)
      const sig = this.sigFor(this.open);
      if (sig !== this.panelSig) this.renderPanel();
    } else if (this.open === 'clipboard') this.refreshClipRemote();
  }

  private sigFor(k: PanelKind): string {
    const v = this.v;
    switch (k) {
      case 'displays':
        return JSON.stringify([k, v.displays, v.currentDisplay]);
      case 'quality':
        return JSON.stringify([k, v.quality, v.media?.targetBitrate, v.media?.targetFps]);
      case 'sessions':
        return JSON.stringify([k, v.sessions, v.selfId, Math.floor(Date.now() / 60000)]);
      case 'keys':
        return JSON.stringify([k, v.hostInfo?.os]);
      case 'actions':
        return JSON.stringify([k, v.inputBlocked, v.viewOnly, v.hostInfo?.os]);
      default:
        return k;
    }
  }

  // ── 패널 ────────────────────────────────────────────────

  private renderPanel(): void {
    const k = this.open;
    if (!k) return;
    const v = this.v;
    const head = (title: string, extra?: HTMLElement) => h('div.panel-head', null, h('h3', null, title), extra, h('button.icon-btn.sm', { 'aria-label': '닫기', onclick: () => this.closePanel() }, svg(I.x)));
    let body: (HTMLElement | false | null | undefined)[] = [];
    switch (k) {
      case 'displays':
        body = [
          head('화면 선택'),
          h('div.panel-note', null, '모든 시청자에게 같은 화면이 보입니다.'),
          ...v.displays.map((d, i) =>
            h(
              `button.opt${d.id === v.currentDisplay ? '.sel' : ''}`,
              {
                type: 'button',
                onclick: () => {
                  v.control({ t: 'display', id: d.id });
                  v.currentDisplay = d.id;
                  this.renderPanel();
                },
              },
              h('span.opt-title', null, `${i + 1}. ${d.primary ? '주 모니터' : '모니터'} ${d.name ? `(${d.name.replace(/^\\\\\.\\/, '')})` : ''}`),
              h('span.opt-desc', null, `${d.width}×${d.height}${d.scale && d.scale !== 1 ? ` · 배율 ${Math.round(d.scale * 100)}%` : ''}`),
            ),
          ),
        ];
        break;
      case 'keys': {
        const list = v.hostInfo?.os === 'macos' ? MAC_KEYS : WIN_KEYS;
        body = [
          head('특수 키 보내기'),
          h(
            'div.keys-grid',
            null,
            ...list.map((it) =>
              h(
                'button.keyitem',
                {
                  type: 'button',
                  onclick: () => {
                    it.run(v);
                    if (v.touchUi) this.closePanel();
                  },
                },
                h('span.k', null, it.label),
                it.hint && h('span.hint', null, it.hint),
              ),
            ),
          ),
        ];
        break;
      }
      case 'quality': {
        const q = v.quality;
        const cur = presetOf(q);
        const m = v.media;
        const now = q
          ? q.auto
            ? `지금 적용: 자동 (최대 ${(q.maxBitrate / 1e6).toFixed(1)} Mbps · ${q.maxFps}fps · 해상도 ${Math.round(q.scale * 100)}%)${m && m.targetBitrate ? ` — 지금 목표 ${(m.targetBitrate / 1e6).toFixed(1)} Mbps · ${m.targetFps}fps` : ''}`
            : `지금 적용: ${(q.maxBitrate / 1e6).toFixed(1)} Mbps · ${q.maxFps}fps · 해상도 ${Math.round(q.scale * 100)}%`
          : '지금 적용된 값을 아직 받지 못했습니다.';
        body = [
          head('화질'),
          h('div.panel-note', null, now, h('br'), '이 PC 를 보는 모든 시청자에게 공통으로 적용됩니다.'),
          ...PRESETS.map((p) =>
            h(
              `button.opt${cur === p.id ? '.sel' : ''}`,
              {
                type: 'button',
                onclick: () => {
                  if (v.control({ t: 'quality', maxBitrate: p.q.maxBitrate, maxFps: p.q.maxFps, scale: p.q.scale, auto: p.q.auto })) toast(`화질: ${p.label}`, { ms: 1800 });
                  else toast('연결되지 않아 바꿀 수 없습니다', { level: 'warn' });
                },
              },
              h('span.opt-title', null, p.label),
              h('span.opt-desc', null, p.desc),
            ),
          ),
        ];
        break;
      }
      case 'sessions': {
        const list = v.sessions;
        body = [
          head(`이 PC 에 연결된 세션 ${list.length}`),
          !list.length && h('div.panel-note', null, '세션 정보를 기다리는 중…'),
          ...list.map((s) => {
            const l = sessionLabel(s);
            const me = s.id === v.selfId;
            return h(
              `div.sess${s.kind === 'ai' ? '.ai' : ''}${me ? '.me' : ''}`,
              null,
              h('div.sess-ic', null, svg(s.kind === 'ai' ? I.bot : s.client?.platform === 'android' || s.client?.platform === 'ios' ? I.phone : I.monitor)),
              h(
                'div.sess-text',
                null,
                h('div.sess-who', null, l.title, me && h('span.badge.self', null, '나'), s.kind === 'ai' && h('span.badge.ai', null, 'AI'), s.viewOnly && h('span.badge', null, '보기 전용')),
                h('div.sess-sub', null, [l.sub, sinceText(s.since), s.addr].filter(Boolean).join(' · ')),
              ),
              me
                ? h('button.btn.sm.ghost', { type: 'button', onclick: () => v.disconnect() }, '내 연결 끊기')
                : confirmButton('끊기', '정말 끊기', () => {
                    if (!v.control({ t: 'kick', id: s.id })) toast('연결되지 않아 끊을 수 없습니다', { level: 'warn' });
                    else toast(`${l.title} 세션을 끊었습니다`, { level: 'ok' });
                  }),
            );
          }),
        ];
        break;
      }
      case 'clipboard':
        body = this.clipboardPanel(head);
        break;
      case 'files':
        body = this.filesPanel(head);
        break;
      case 'actions':
        body = this.actionsPanel(head);
        break;
    }
    this.panelSig = this.sigFor(k);
    this.panel.className = `panel panel-${k}`;
    this.panel.replaceChildren(...body.filter((x): x is HTMLElement => !!x));
  }

  private clipRemoteEl: HTMLTextAreaElement | null = null;

  private refreshClipRemote(): void {
    if (this.clipRemoteEl && this.clipRemoteEl.value !== this.v.remoteClip) this.clipRemoteEl.value = this.v.remoteClip;
  }

  private clipboardPanel(head: (t: string, extra?: HTMLElement) => HTMLElement): HTMLElement[] {
    const v = this.v;
    const remote = h('textarea.input.area', { readOnly: true, rows: 3, placeholder: '원격 PC 에서 아직 복사한 내용이 없습니다' }) as HTMLTextAreaElement;
    remote.value = v.remoteClip;
    this.clipRemoteEl = remote;
    const local = h('textarea.input.area', { rows: 3, placeholder: '원격으로 보낼 글을 붙여넣거나 입력하세요' }) as HTMLTextAreaElement;
    const n = native();
    const canRead = !!n || (!!navigator.clipboard?.readText && window.isSecureContext);
    v.remoteClipUnread = false;
    return [
      head('클립보드'),
      h('div.panel-note', null, settings().clipboardSync ? '자동 동기화 켜짐: 원격에서 복사하면 여기에도, 여기서 Ctrl/Cmd+V 하면 원격에도 들어갑니다.' : '자동 동기화가 꺼져 있습니다 (설정에서 켤 수 있음).'),
      h('div.sub-title', null, '원격 PC → 이 기기'),
      remote,
      h(
        'div.row',
        null,
        h(
          'button.btn.sm',
          {
            type: 'button',
            onclick: async () => {
              const ok = await copyText(v.remoteClip);
              toast(ok ? '이 기기 클립보드에 복사했습니다' : '복사하지 못했습니다. 위 칸에서 직접 선택해 복사해 주세요.', { level: ok ? 'ok' : 'warn' });
            },
          },
          svg(I.copy),
          h('span', null, '복사'),
        ),
      ),
      h('div.sub-title', null, '이 기기 → 원격 PC'),
      local,
      h(
        'div.row',
        null,
        canRead &&
          h(
            'button.btn.sm.ghost',
            {
              type: 'button',
              onclick: async () => {
                try {
                  local.value = n ? await n.clipboardRead() : await navigator.clipboard.readText();
                } catch {
                  toast('클립보드를 읽지 못했습니다 (권한 거부)', { level: 'warn' });
                }
              },
            },
            svg(I.clipboard),
            h('span', null, '내 클립보드 가져오기'),
          ),
        h(
          'button.btn.sm',
          {
            type: 'button',
            onclick: () => {
              if (!local.value) return;
              if (v.viewOnly) return v.toastViewOnly();
              if (v.sendClip(local.value, true)) toast('원격 클립보드에 넣었습니다 — 원격에서 Ctrl+V 로 붙여넣으세요', { level: 'ok' });
              else toast('보내지 못했습니다 (연결 확인)', { level: 'warn' });
            },
          },
          svg(I.send),
          h('span', null, '원격 클립보드에 넣기'),
        ),
        h(
          'button.btn.sm.primary',
          {
            type: 'button',
            title: '원격 PC 에 키보드로 치듯 입력합니다 (클립보드가 안 되는 곳에서)',
            onclick: () => {
              if (!local.value) return;
              if (!v.canInput()) return v.toastViewOnly();
              v.send({ t: 'txt', s: local.value });
              toast('원격에 입력했습니다', { level: 'ok', ms: 1500 });
            },
          },
          svg(I.keyboard),
          h('span', null, '원격에 타이핑'),
        ),
      ),
      ...this.clipImageSection(),
    ];
  }

  /** 클립보드 패널의 이미지 부분 (clipImage 기능이 있을 때) */
  private clipImageSection(): HTMLElement[] {
    const v = this.v;
    if (!v.features.has('clipImage')) return [];
    const ci = v.clipImages;
    const r = ci.remote;
    const out: HTMLElement[] = [h('div.sub-title', null, '이미지')];
    if (r) {
      out.push(
        h(
          'div.clip-img',
          null,
          ci.url ? h('img.clip-preview', { src: ci.url, alt: '원격 클립보드 이미지' }) : h('div.clip-ph', null, svg(I.image), h('span', null, ci.busy ? '받는 중…' : `원격 PC 클립보드: ${r.width}×${r.height} 이미지`)),
          h(
            'div.row',
            null,
            !ci.url &&
              h(
                'button.btn.sm.ghost',
                {
                  type: 'button',
                  disabled: ci.busy,
                  onclick: async () => {
                    try {
                      await ci.fetch();
                    } catch (e) {
                      toast(`이미지를 받지 못했습니다: ${(e as Error).message}`, { level: 'error' });
                    }
                    if (this.open === 'clipboard') this.renderPanel();
                  },
                },
                svg(I.download),
                h('span', null, '미리 보기'),
              ),
            canWriteImageClipboard() &&
              h(
                'button.btn.sm',
                {
                  type: 'button',
                  onclick: async () => {
                    await ci.copyToLocal();
                    if (this.open === 'clipboard') this.renderPanel();
                  },
                },
                svg(I.copy),
                h('span', null, '이 기기에 복사'),
              ),
            h('button.btn.sm.ghost', { type: 'button', onclick: () => void ci.save().then(() => this.open === 'clipboard' && this.renderPanel()) }, svg(I.download), h('span', null, '파일로 저장')),
          ),
        ),
      );
    } else out.push(h('div.panel-note', null, '원격 PC 에서 이미지를 복사하면 여기에 나타납니다.'));
    out.push(
      h(
        'div.row',
        null,
        h('button.btn.sm.ghost', { type: 'button', disabled: v.viewOnly, onclick: () => this.imageInput.click() }, svg(I.image), h('span', null, '이미지 골라 원격에 넣기')),
        canReadImageClipboard() &&
          h('button.btn.sm.ghost', { type: 'button', disabled: v.viewOnly, onclick: () => void ci.sendLocalClipboard() }, svg(I.clipboard), h('span', null, '내 클립보드 이미지 보내기')),
      ),
      h('div.panel-note.small', null, '원격 화면에서 Ctrl/Cmd+V 로 이미지를 붙여넣어도 원격 클립보드로 들어갑니다.'),
    );
    if (r) ci.unread = false;
    return out;
  }

  private updateFileCount(): void {
    const fc = this.btn.files?.querySelector('.tb-count') as HTMLElement | null;
    if (!fc) return;
    const n = this.v.files.pendingCount + this.v.fs.activeDownloads;
    fc.textContent = n ? String(n) : '';
    fc.hidden = !n;
  }

  private actionsPanel(head: (t: string, extra?: HTMLElement) => HTMLElement): HTMLElement[] {
    const v = this.v;
    const win = v.hostInfo?.os === 'windows';
    const blocked = !!v.inputBlocked;
    const item = (icon: string, title: string, desc: string, run: () => void, cls = '') =>
      h(`button.opt.act${cls}`, { type: 'button', disabled: v.viewOnly, onclick: run }, h('span.opt-title', null, svg(icon), title), h('span.opt-desc', null, desc));
    const confirmThen = async (title: string, text: string, ok: string, a: Parameters<typeof v.action>[0]) => {
      this.closePanel();
      const r = await ask({ title, text, ok, danger: true });
      if (r === 'ok' && v.action(a)) toast('요청을 보냈습니다', { ms: 1500 });
    };
    return [
      head('원격 동작'),
      ...(v.viewOnly ? [h('div.panel-note', null, '보기 전용 상태에서는 쓸 수 없습니다.')] : []),
      item(I.lock, '화면 잠그기', '원격 PC 를 잠금 화면으로 바꿉니다. 다시 쓰려면 그 PC 의 비밀번호가 필요합니다.', () =>
        void confirmThen('화면 잠그기', '원격 PC 를 잠급니다. 원격 PC 앞의 사람도, 이 화면에서도 비밀번호를 입력해야 다시 쓸 수 있습니다. 계속할까요?', '잠그기', 'lockScreen'),
      ),
      blocked
        ? item(I.ban, '입력 차단 풀기', `원격 PC 앞의 키보드·마우스를 다시 쓸 수 있게 합니다.${v.inputBlocked?.by ? ` (켠 사람: ${v.inputBlocked.by})` : ''}`, () => {
            this.closePanel();
            if (v.action('unblockInput')) toast('입력 차단 풀기를 요청했습니다', { ms: 1500 });
          }, '.on')
        : item(
            I.ban,
            '원격 입력 차단',
            `원격 PC 앞의 키보드·마우스 입력을 막습니다 (내 원격 조작은 됩니다).${win ? ' 원격 PC 에서 Ctrl+Alt+Del 을 누르면 풀립니다.' : ''} 조작하는 시청자가 모두 나가면 자동으로 풀립니다.`,
            () =>
              void confirmThen(
                '원격 입력 차단',
                `원격 PC 앞의 사람이 키보드·마우스를 쓸 수 없게 됩니다.${win ? ' (원격 PC 에서 Ctrl+Alt+Del 을 누르면 풀립니다)' : ''} 계속할까요?`,
                '입력 막기',
                'blockInput',
              ),
          ),
      item(I.refresh, '에이전트 다시 시작', 'TailDesk 에이전트를 다시 시작합니다. 잠시 끊겼다가 자동으로 다시 연결됩니다.', () =>
        void confirmThen('에이전트 다시 시작', '이 PC 에 연결된 모든 시청자의 연결이 잠시 끊깁니다. 계속할까요?', '다시 시작', 'restartAgent'),
      ),
    ];
  }

  private filesPanel(head: (t: string, extra?: HTMLElement) => HTMLElement): HTMLElement[] {
    const v = this.v;
    const items = v.files.list.slice().reverse();
    return [
      head('파일 보내기'),
      h('div.panel-note', null, '원격 PC 의 다운로드 폴더에 저장됩니다. 화면에 파일을 끌어다 놓아도 됩니다.'),
      h(
        'div.row',
        null,
        h('button.btn.sm.primary', { type: 'button', disabled: v.viewOnly, onclick: () => this.fileInput.click() }, svg(I.upload), h('span', null, '파일 선택')),
        items.some((u) => u.state === 'done' || u.state === 'error' || u.state === 'canceled') && h('button.btn.sm.ghost', { type: 'button', onclick: () => v.files.clearDone() }, '끝난 항목 지우기'),
      ),
      ...items.map((u) => {
        const pct = u.file.size ? Math.min(100, (u.sent / u.file.size) * 100) : u.state === 'done' ? 100 : 0;
        return h(
          `div.upload.${u.state}`,
          null,
          h('div.up-ic', null, svg(u.state === 'done' ? I.check : u.state === 'error' ? I.alert : I.file)),
          h('div.up-text', null, h('div.up-name', { title: u.file.name }, u.file.name), h('div.up-sub', null, uploadText(u)), (u.state === 'sending' || u.state === 'waiting') && h('div.progress', null, h('div.bar', { style: `width:${pct.toFixed(1)}%` }))),
          (u.state === 'queued' || u.state === 'sending') && h('button.icon-btn.sm', { type: 'button', 'aria-label': '취소', title: '취소', onclick: () => v.files.cancel(u.id) }, svg(I.x)),
        );
      }),
    ];
  }
}

/** 파일 관리자와 채팅을 나란히 둘 만큼 넓은가 (styles.css 의 1240px 와 같음) */
function wideEnough(): boolean {
  return window.matchMedia('(min-width: 1240px)').matches;
}

/** 아이콘이 바뀔 때만 SVG 를 새로 만든다 */
function setIcon(btn: HTMLButtonElement, icon: string): void {
  if (btn.dataset.icon === icon) return;
  btn.dataset.icon = icon;
  const old = btn.querySelector('svg');
  const el = svg(icon);
  if (old) old.replaceWith(el);
  else btn.prepend(el);
}
