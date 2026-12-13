// 모바일: 소프트 키보드(숨겨진 입력칸) + 특수키 줄.
//
// 숨겨진 textarea 에 보이지 않는 표식 문자(SENT)를 넣어 두고, input 이벤트마다 표식과 비교해
// 지워진 개수만큼 Backspace, 새로 들어온 글자는 txt 로 보낸 뒤 다시 표식으로 되돌린다.
// (안드로이드 키보드는 keydown 에 keyCode 229 만 주는 경우가 많아서 값 비교가 가장 안정적)
// 한글 조합 중(compositionstart~end)엔 건드리지 않고 미리보기만 보여 준다.
import { h, svg } from '../dom';
import { I } from '../icons';
import type { Viewer } from './viewer';

const SENT = '\u200b'.repeat(8);

const MOD_KEYS: [string, string][] = [
  ['ControlLeft', 'Ctrl'],
  ['AltLeft', 'Alt'],
  ['ShiftLeft', 'Shift'],
  ['MetaLeft', 'Win'],
];

const ROW: [string, string][] = [
  ['Escape', 'Esc'],
  ['Tab', 'Tab'],
  ['ArrowLeft', '←'],
  ['ArrowUp', '↑'],
  ['ArrowDown', '↓'],
  ['ArrowRight', '→'],
  ['Backspace', '⌫'],
  ['Delete', 'Del'],
  ['Enter', 'Enter'],
  ['Lang1', '한/영'],
  ['Home', 'Home'],
  ['End', 'End'],
  ['PageUp', 'PgUp'],
  ['PageDown', 'PgDn'],
  ...Array.from({ length: 12 }, (_, i): [string, string] => [`F${i + 1}`, `F${i + 1}`]),
  ['PrintScreen', 'PrtSc'],
  ['Insert', 'Ins'],
];

/** 조합키와 함께 보낼 때 글자 → code */
function codeForChar(ch: string): string | null {
  const c = ch.toLowerCase();
  if (/^[a-z]$/.test(c)) return `Key${c.toUpperCase()}`;
  if (/^[0-9]$/.test(c)) return `Digit${c}`;
  const map: Record<string, string> = {
    ' ': 'Space',
    '-': 'Minus',
    '=': 'Equal',
    '[': 'BracketLeft',
    ']': 'BracketRight',
    '\\': 'Backslash',
    ';': 'Semicolon',
    "'": 'Quote',
    '`': 'Backquote',
    ',': 'Comma',
    '.': 'Period',
    '/': 'Slash',
    '\t': 'Tab',
    '\n': 'Enter',
  };
  return map[c] || null;
}

/** 소프트/하드웨어 키보드 keydown 에서 바로 키로 보낼 것들 */
const DIRECT_KEYS = new Set([
  'Escape',
  'Tab',
  'ArrowLeft',
  'ArrowRight',
  'ArrowUp',
  'ArrowDown',
  'Delete',
  'Home',
  'End',
  'PageUp',
  'PageDown',
  'Insert',
  'F1',
  'F2',
  'F3',
  'F4',
  'F5',
  'F6',
  'F7',
  'F8',
  'F9',
  'F10',
  'F11',
  'F12',
]);

export class SoftKeys {
  readonly ime: HTMLTextAreaElement;
  private readonly bar: HTMLElement;
  private readonly preview: HTMLElement;
  private readonly kbdBtn: HTMLButtonElement;
  private mods = new Map<string, HTMLButtonElement>();
  private held = new Set<string>();
  private composing = false;
  private barVisible = true;
  private cleanups: (() => void)[] = [];

  constructor(private v: Viewer) {
    this.ime = h('textarea.ime', {
      autocomplete: 'off',
      autocapitalize: 'off',
      autocorrect: 'off',
      spellcheck: 'false',
      'aria-label': '원격 입력',
      enterkeyhint: 'enter',
      rows: 1,
    }) as HTMLTextAreaElement;
    this.ime.value = SENT;
    this.preview = h('div.ime-preview', { hidden: true });

    this.kbdBtn = this.button('kbd', svg(I.keyboard), () => this.toggleKeyboard(), '키보드');
    const items: HTMLElement[] = [this.kbdBtn];
    for (const [code, label] of MOD_KEYS) {
      const b = this.button(code, label, () => this.toggleMod(code), `${label} 고정`);
      b.classList.add('mod');
      this.mods.set(code, b);
      items.push(b);
    }
    for (const [code, label] of ROW) items.push(this.button(code, label, () => this.tap(code)));
    items.push(this.button('sas', 'Ctrl+Alt+Del', () => v.sas()));
    this.bar = h('div.softbar', { role: 'toolbar', 'aria-label': '특수키' }, ...items);

    v.el.append(this.preview, this.bar, this.ime);

    const ime = this.ime;
    const on = <K extends keyof HTMLElementEventMap>(el: HTMLElement, ev: K, fn: (e: HTMLElementEventMap[K]) => void) => {
      el.addEventListener(ev, fn as EventListener);
      this.cleanups.push(() => el.removeEventListener(ev, fn as EventListener));
    };
    on(ime, 'compositionstart', () => {
      this.composing = true;
    });
    on(ime, 'compositionupdate', () => this.showPreview());
    on(ime, 'compositionend', () => {
      this.composing = false;
      // 일부 키보드는 compositionend 뒤에 input 이 한 번 더 오므로 한 틱 미룸
      setTimeout(() => this.flush(), 0);
    });
    on(ime, 'input', (e) => {
      if ((e as InputEvent).isComposing || this.composing) {
        this.showPreview();
        return;
      }
      this.flush();
    });
    on(ime, 'keydown', (e) => this.onKeyDown(e));
    on(ime, 'focus', () => this.refresh());
    on(ime, 'blur', () => {
      if (this.composing) {
        this.composing = false;
        this.flush();
      }
      this.refresh();
    });

    const vv = window.visualViewport;
    if (vv) {
      const onVv = () => this.position();
      vv.addEventListener('resize', onVv);
      vv.addEventListener('scroll', onVv);
      this.cleanups.push(() => {
        vv.removeEventListener('resize', onVv);
        vv.removeEventListener('scroll', onVv);
      });
    }
    this.refresh();
  }

  destroy(): void {
    for (const c of this.cleanups) c();
    document.body.classList.remove('softbar-on');
  }

  imeFocused(): boolean {
    return document.activeElement === this.ime;
  }

  /** 도구 막대의 '특수키 줄' 토글 */
  toggleBar(): void {
    this.barVisible = !this.barVisible;
    this.refresh();
  }

  get barShown(): boolean {
    return this.barVisible;
  }

  refresh(): void {
    const show = this.v.touchUi && this.barVisible;
    this.bar.hidden = !show;
    this.v.el.classList.toggle('softbar-on', show);
    document.body.classList.toggle('softbar-on', show);
    this.kbdBtn.classList.toggle('on', this.imeFocused());
    this.position();
    this.v.toolbar?.update();
  }

  /** 소프트 키보드 열기/닫기 (사용자 탭 안에서 불러야 키보드가 뜬다) */
  toggleKeyboard(): void {
    if (this.imeFocused()) {
      this.ime.blur();
      this.v.focusStage();
    } else {
      if (!this.v.canInput()) {
        this.v.toastViewOnly();
        return;
      }
      this.ime.value = SENT;
      this.ime.focus({ preventScroll: true });
      try {
        this.ime.setSelectionRange(SENT.length, SENT.length);
      } catch {
        /* 무시 */
      }
    }
    this.refresh();
  }

  /** 연결 끊김·포커스 잃음: 고정된 조합키 해제 (원격엔 rel 이 따로 감) */
  resetModifiers(): void {
    this.held.clear();
    for (const b of this.mods.values()) b.classList.remove('on');
  }

  private position(): void {
    const vv = window.visualViewport;
    let off = 0;
    if (vv) off = Math.max(0, window.innerHeight - vv.height - vv.offsetTop);
    this.v.el.style.setProperty('--kb-offset', `${off}px`);
  }

  private button(code: string, label: string | Node, run: () => void, title?: string): HTMLButtonElement {
    const b = h('button.kbtn', { type: 'button', 'data-code': code, title: title || (typeof label === 'string' ? label : '') }, label) as HTMLButtonElement;
    // 누를 때 입력칸 포커스를 뺏지 않게 (소프트 키보드 유지)
    b.addEventListener('pointerdown', (e) => e.preventDefault());
    b.addEventListener('mousedown', (e) => e.preventDefault());
    b.addEventListener('click', (e) => {
      e.preventDefault();
      run();
    });
    return b;
  }

  private toggleMod(code: string): void {
    if (!this.v.canInput()) {
      this.v.toastViewOnly();
      return;
    }
    const b = this.mods.get(code)!;
    if (this.held.has(code)) {
      this.held.delete(code);
      this.v.send({ t: 'ku', c: code });
      b.classList.remove('on');
    } else {
      this.held.add(code);
      this.v.send({ t: 'kd', c: code });
      b.classList.add('on');
    }
  }

  private tap(code: string): void {
    if (!this.v.canInput()) {
      this.v.toastViewOnly();
      return;
    }
    this.v.send({ t: 'kd', c: code });
    this.v.send({ t: 'ku', c: code });
  }

  private onKeyDown(e: KeyboardEvent): void {
    if (e.isComposing || this.composing || e.keyCode === 229) return;
    const v = this.v;
    if (!v.canInput()) return;
    const code = e.code;
    const withMods = this.held.size > 0 || e.ctrlKey || e.altKey || e.metaKey;
    if (e.key === 'Enter' || code === 'Enter' || code === 'NumpadEnter') {
      e.preventDefault();
      this.tap('Enter');
      return;
    }
    if (e.key === 'Backspace' || code === 'Backspace') {
      e.preventDefault();
      this.tap('Backspace');
      return;
    }
    if (DIRECT_KEYS.has(code) || DIRECT_KEYS.has(e.key)) {
      e.preventDefault();
      this.tap(DIRECT_KEYS.has(code) ? code : e.key);
      return;
    }
    // 하드웨어 키보드로 조합키+글자
    if (withMods && code && code !== 'Unidentified' && !/^(Shift|Control|Alt|Meta)/.test(code)) {
      e.preventDefault();
      const extra = [e.ctrlKey && 'ControlLeft', e.altKey && 'AltLeft', e.metaKey && 'MetaLeft'].filter((x): x is string => !!x && !this.held.has(x));
      for (const m of extra) v.send({ t: 'kd', c: m });
      this.tap(code);
      for (const m of extra.reverse()) v.send({ t: 'ku', c: m });
    }
  }

  private showPreview(): void {
    const text = this.ime.value.replace(/\u200b/g, '');
    this.preview.textContent = text;
    this.preview.hidden = !text;
  }

  private flush(): void {
    const val = this.ime.value;
    this.preview.hidden = true;
    if (val === SENT) return;
    let p = 0;
    while (p < SENT.length && p < val.length && val[p] === SENT[p]) p++;
    const deleted = SENT.length - p;
    const added = val.slice(p).replace(/\u200b/g, '');
    this.reset();
    const v = this.v;
    if (!v.canInput()) return;
    for (let i = 0; i < deleted; i++) this.tap('Backspace');
    if (added) this.sendText(added);
  }

  private reset(): void {
    this.ime.value = SENT;
    try {
      this.ime.setSelectionRange(SENT.length, SENT.length);
    } catch {
      /* 무시 */
    }
  }

  private sendText(s: string): void {
    const v = this.v;
    // 조합키가 고정돼 있으면 글자를 키로 (Ctrl+C 등)
    if (this.held.size && [...this.held].some((m) => m !== 'ShiftLeft')) {
      for (const ch of s) {
        const code = codeForChar(ch);
        if (code) this.tap(code);
        else v.send({ t: 'txt', s: ch });
      }
      return;
    }
    const parts = s.split(/(\n|\t)/);
    for (const part of parts) {
      if (part === '\n') this.tap('Enter');
      else if (part === '\t') this.tap('Tab');
      else if (part) v.send({ t: 'txt', s: part });
    }
  }
}
