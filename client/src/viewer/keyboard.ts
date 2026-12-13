// 데스크톱 키보드: 편집 불가 요소(.stage, tabindex)에 포커스를 둬서 로컬 IME 가 끼지 않게 하고
// keydown/keyup 의 code 를 그대로 kd/ku 로 보낸다 (한글 조합은 원격 IME 가 함).
import { native, isMac } from '../env';
import { cmdToCtrlActive, settings } from '../settings';
import { isTextField, type Viewer } from './viewer';

const MODIFIERS = new Set(['ShiftLeft', 'ShiftRight', 'ControlLeft', 'ControlRight', 'AltLeft', 'AltRight', 'MetaLeft', 'MetaRight', 'CapsLock', 'Fn', 'FnLock']);

interface Mapped {
  code: string;
  /** 누를 때 바로 누르고 떼기 (한/영처럼 토글형) */
  tap: boolean;
}

export class DesktopKeyboard {
  /** 로컬 code → 원격에 보낸 code (뗄 때 같은 것을 떼기 위해) */
  private down = new Map<string, string>();
  private awaitingPaste = 0;
  private pasteTimer = 0;
  private locked = false;
  private capsDown: { at: number; state: boolean } | null = null;

  constructor(private v: Viewer) {
    window.addEventListener('keydown', this.onDown, true);
    window.addEventListener('keyup', this.onUp, true);
    document.addEventListener('fullscreenchange', this.onFullscreen);
  }

  destroy(): void {
    window.removeEventListener('keydown', this.onDown, true);
    window.removeEventListener('keyup', this.onUp, true);
    document.removeEventListener('fullscreenchange', this.onFullscreen);
    this.unlock();
  }

  /** 로컬 상태만 비움 (원격엔 rel 을 따로 보냄) */
  reset(): void {
    this.down.clear();
    if (this.awaitingPaste) {
      this.awaitingPaste = 0;
      clearTimeout(this.pasteTimer);
      this.v.release();
    }
  }

  /** 이 키 이벤트를 원격으로 보낼 대상인가 */
  private mine(e: KeyboardEvent): boolean {
    if (this.v.softkeys.imeFocused()) return false; // 모바일 입력칸은 SoftKeys 가 처리
    const t = e.target;
    if (isTextField(t)) return false;
    if (t instanceof Element && t.closest('.modal-wrap, .panel, .toolbar, .side-panel')) return false;
    const a = document.activeElement;
    return a === this.v.stage || a === document.body || a === null || a === this.v.el || this.v.el.contains(a);
  }

  private map(code: string): Mapped {
    const s = settings();
    const mac = isMac();
    if (code === 'MetaRight' && mac && s.rightCmdHangul) return { code: 'Lang1', tap: true };
    if (code === 'CapsLock' && s.capsHangul) return { code: 'Lang1', tap: true };
    if ((code === 'MetaLeft' || code === 'MetaRight') && cmdToCtrlActive(this.v.hostInfo?.os || '')) {
      return { code: code === 'MetaLeft' ? 'ControlLeft' : 'ControlRight', tap: false };
    }
    // 맥 CapsLock 은 켤 때 keydown, 끌 때 keyup 만 온다 → 이벤트마다 한 번 누르고 떼기
    if (code === 'CapsLock' && mac) return { code, tap: true };
    return { code, tap: false };
  }

  private isPasteCombo(e: KeyboardEvent): boolean {
    if (e.code === 'Insert' && e.shiftKey) return true;
    const mod = isMac() ? e.metaKey : e.ctrlKey;
    return mod && !e.altKey && e.code === 'KeyV';
  }

  private onDown = (e: KeyboardEvent): void => {
    if (!this.mine(e)) return;
    if (e.isComposing) return;
    const code = e.code;
    if (!code || code === 'Unidentified') return;
    if (!this.v.canInput()) return; // 보기 전용·미연결: 로컬 기본 동작 유지
    const m = this.map(code);

    // 붙여넣기: 원격 클립보드를 먼저 맞춘 뒤 키를 보낸다
    if (settings().clipboardSync && this.isPasteCombo(e) && !e.repeat) {
      const n = native();
      this.v.hold();
      if (n) {
        e.preventDefault();
        void n
          .clipboardRead()
          .then((t) => this.v.sendClip(t))
          .catch(() => false)
          .then((sent) => window.setTimeout(() => this.v.release(), sent ? 60 : 0));
      } else {
        // 기본 동작을 막지 않아야 브라우저가 paste 이벤트를 낸다 (편집 요소가 아니라 실제로 붙여넣어지진 않음)
        this.awaitingPaste++;
        clearTimeout(this.pasteTimer);
        this.pasteTimer = window.setTimeout(() => this.finishPaste(false), 200);
      }
      this.press(code, m, e);
      return;
    }

    e.preventDefault();
    e.stopPropagation();
    this.press(code, m, e);
  };

  private press(code: string, m: Mapped, e: KeyboardEvent): void {
    if (code === 'CapsLock') this.capsDown = { at: performance.now(), state: e.getModifierState('CapsLock') };
    if (m.tap) {
      this.v.send({ t: 'kd', c: m.code });
      this.v.send({ t: 'ku', c: m.code });
      return;
    }
    this.v.send({ t: 'kd', c: m.code });
    // 맥 크롬: Cmd 를 누른 동안엔 다른 키의 keyup 이 오지 않는다 → 바로 떼기
    if (isMac() && e.metaKey && !MODIFIERS.has(code)) {
      this.v.send({ t: 'ku', c: m.code });
      return;
    }
    this.down.set(code, m.code);
  }

  /** document 의 paste 이벤트에서 호출 */
  onPaste(text: string): void {
    if (!this.awaitingPaste) {
      // 단축키 없이 메뉴 등으로 붙여넣음 → 원격 클립보드만 맞춰 둠
      if (settings().clipboardSync && this.v.canInput()) this.v.sendClip(text);
      return;
    }
    const sent = settings().clipboardSync ? this.v.sendClip(text) : false;
    this.finishPaste(sent);
  }

  private finishPaste(sent: boolean): void {
    if (!this.awaitingPaste) return;
    this.awaitingPaste--;
    clearTimeout(this.pasteTimer);
    // 클립보드(control 채널)가 키(input 채널)보다 먼저 처리되도록 잠깐 기다림
    window.setTimeout(() => this.v.release(), sent ? 60 : 0);
  }

  private onUp = (e: KeyboardEvent): void => {
    const code = e.code;
    const wasDown = this.down.get(code);
    if (!wasDown && !this.mine(e)) return;
    if (!code) return;
    if (this.v.canInput()) {
      e.preventDefault();
      e.stopPropagation();
    }
    const m = this.map(code);
    if (m.tap) {
      // 맥 CapsLock: 크롬 버전에 따라 (가) 켤 때 keydown·끌 때 keyup 만 오거나 (나) 누를 때마다 둘 다 온다.
      // 같은 누름의 keyup 은 keydown 과 CapsLock 상태가 같으므로 무시, 상태가 다르거나 keydown 이 없었으면 (가)의 '끄기'.
      if (code === 'CapsLock' && isMac() && this.v.canInput()) {
        const d = this.capsDown;
        this.capsDown = null;
        const samePress = d && d.state === e.getModifierState('CapsLock') && performance.now() - d.at < 2000;
        if (!samePress) {
          this.v.send({ t: 'kd', c: m.code });
          this.v.send({ t: 'ku', c: m.code });
        }
      }
      return;
    }
    if (wasDown) {
      this.v.send({ t: 'ku', c: wasDown });
      this.down.delete(code);
    }
    // Cmd 를 떼면 혹시 남은 일반 키도 모두 뗌
    if (isMac() && (code === 'MetaLeft' || code === 'MetaRight')) {
      for (const [k, sent] of this.down) {
        if (!MODIFIERS.has(k)) {
          this.v.send({ t: 'ku', c: sent });
          this.down.delete(k);
        }
      }
    }
  };

  // ── 전체 화면에서 Keyboard Lock (Esc·Cmd+W 등도 원격으로) ──

  private onFullscreen = (): void => {
    if (document.fullscreenElement) void this.lock();
    else this.unlock();
    this.v.toolbar.update();
  };

  private async lock(): Promise<void> {
    const kb = (navigator as Navigator & { keyboard?: { lock(keys?: string[]): Promise<void>; unlock(): void } }).keyboard;
    if (!kb?.lock) return;
    try {
      await kb.lock();
      this.locked = true;
    } catch {
      this.locked = false;
    }
  }

  private unlock(): void {
    const kb = (navigator as Navigator & { keyboard?: { unlock(): void } }).keyboard;
    if (this.locked && kb?.unlock) kb.unlock();
    this.locked = false;
  }

  get keyboardLocked(): boolean {
    return this.locked;
  }
}
