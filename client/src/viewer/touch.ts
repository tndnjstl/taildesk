// 터치 입력 (안드로이드 앱이 주 사용처).
//
// 트랙패드 모드(기본): 한 손가락 이동 = 커서 상대 이동, 탭 = 클릭, 두 손가락 탭 = 우클릭,
//   세 손가락 탭 = 가운데 클릭, 두 손가락 드래그 = 스크롤, 길게 누르고 드래그 = 끌기.
// 직접 터치 모드: 탭한 곳 클릭, 끌면 드래그, 길게 누르면 우클릭.
// 공통: 두 손가락 벌리기/오므리기 = 확대/축소, 확대 중엔 화면이 커서를 따라감(직접 모드는 두 손가락으로 이동).
import { settings } from '../settings';
import type { Viewer } from './viewer';

interface Pt {
  x: number;
  y: number;
  sx: number;
  sy: number;
  t: number;
}

type Gesture = 'none' | 'one' | 'drag' | 'two' | 'pinch' | 'scroll' | 'pan' | 'ignore';

const TAP_MS = 260;
const TAP_SLOP = 10;
const LONG_MS = 480;

export class TouchInput {
  private pts = new Map<number, Pt>();
  private g: Gesture = 'none';
  private maxPts = 0;
  private longTimer = 0;
  private downAt = 0;
  private cursor = { x: 0.5, y: 0.5 };
  private last = { x: 0, y: 0, t: 0 };
  private two = { dist: 0, cx: 0, cy: 0, lastCx: 0, lastCy: 0, t: 0, zoom: 1, rect: { L: 0, T: 0, W: 1, H: 1 } };
  private wheel = { x: 0, y: 0 };
  private wheelRaf = 0;
  private moveRaf = 0;
  private pendingMove: { x: number; y: number } | null = null;

  constructor(private v: Viewer) {
    const st = v.stage;
    st.addEventListener('pointerdown', this.onDown);
    st.addEventListener('pointermove', this.onMove);
    st.addEventListener('pointerup', this.onUp);
    st.addEventListener('pointercancel', this.onCancel);
    // 브라우저의 스크롤·확대·마우스 흉내·포커스 이동 막기 (입력칸 포커스=소프트 키보드 유지)
    const stop = (e: TouchEvent) => {
      if (e.cancelable) e.preventDefault();
    };
    st.addEventListener('touchstart', stop, { passive: false });
    st.addEventListener('touchmove', stop, { passive: false });
    st.addEventListener('touchend', stop, { passive: false });
  }

  destroy(): void {
    clearTimeout(this.longTimer);
    cancelAnimationFrame(this.wheelRaf);
    cancelAnimationFrame(this.moveRaf);
  }

  private get mode(): 'trackpad' | 'direct' {
    return settings().touchMode;
  }

  private onDown = (e: PointerEvent): void => {
    if (e.pointerType !== 'touch') return;
    e.preventDefault();
    const v = this.v;
    v.focusStage();
    const now = performance.now();
    this.pts.set(e.pointerId, { x: e.clientX, y: e.clientY, sx: e.clientX, sy: e.clientY, t: now });
    this.maxPts = Math.max(this.maxPts, this.pts.size);
    const n = this.pts.size;

    if (n === 1) {
      this.g = 'one';
      this.downAt = now;
      this.last = { x: e.clientX, y: e.clientY, t: now };
      // 트랙패드 커서 시작점 = 지금 보이는 원격 커서
      this.cursor = v.localActive || now - v.lastLocal < 1500 ? { ...v.localPos } : { x: v.remotePos.x, y: v.remotePos.y };
      clearTimeout(this.longTimer);
      if (this.mode === 'direct') {
        const p = v.toNorm(e.clientX, e.clientY);
        this.cursor = { x: p.x, y: p.y };
        v.setLocal(p.x, p.y, true);
        if (p.inside && v.canInput()) this.sendMove(p.x, p.y, true);
        this.longTimer = window.setTimeout(() => {
          // 직접 모드: 길게 누름 = 우클릭
          if (this.g === 'one') {
            this.click(2);
            vibrate();
            this.g = 'ignore';
          }
        }, LONG_MS + 120);
      } else {
        this.longTimer = window.setTimeout(() => {
          // 트랙패드: 길게 누름 = 끌기 시작
          if (this.g === 'one') {
            this.g = 'drag';
            if (v.canInput()) {
              this.sendMove(this.cursor.x, this.cursor.y, true);
              v.send({ t: 'md', b: 0 });
            }
            vibrate();
          }
        }, LONG_MS);
      }
    } else if (n === 2) {
      clearTimeout(this.longTimer);
      if (this.g === 'one' || this.g === 'none') {
        this.g = 'two';
        const [a, b] = [...this.pts.values()];
        this.two = {
          dist: dist(a, b),
          cx: (a.x + b.x) / 2,
          cy: (a.y + b.y) / 2,
          lastCx: (a.x + b.x) / 2,
          lastCy: (a.y + b.y) / 2,
          t: now,
          zoom: v.zoom,
          rect: { ...v.rect },
        };
      }
    } else if (n >= 3) {
      if (this.g === 'two') this.g = 'two'; // 세 손가락 탭 판별용으로 유지
    }
  };

  private onMove = (e: PointerEvent): void => {
    if (e.pointerType !== 'touch') return;
    const p = this.pts.get(e.pointerId);
    if (!p) return;
    e.preventDefault();
    const v = this.v;
    const now = performance.now();
    const px = p.x;
    const py = p.y;
    p.x = e.clientX;
    p.y = e.clientY;

    if (this.g === 'one' || this.g === 'drag') {
      if (this.g === 'one' && Math.hypot(p.x - p.sx, p.y - p.sy) > TAP_SLOP) {
        clearTimeout(this.longTimer);
        if (this.mode === 'direct') {
          // 직접 모드: 끌기 시작
          this.g = 'drag';
          if (v.canInput()) v.send({ t: 'md', b: 0 });
        } else {
          this.g = 'one';
        }
      }
      if (this.g === 'one' && this.mode === 'direct') return;
      if (this.mode === 'direct') {
        const n = v.toNorm(p.x, p.y);
        this.cursor = { x: n.x, y: n.y };
      } else {
        // 상대 이동 + 가속
        const dt = Math.max(1, now - this.last.t);
        const dx = p.x - px;
        const dy = p.y - py;
        const speed = Math.hypot(dx, dy) / dt; // px/ms
        const accel = 1 + Math.min(2, Math.max(0, speed - 0.25) * 1.6);
        const k = settings().trackpadSpeed * accel;
        const r = v.rect;
        this.cursor.x = clamp01(this.cursor.x + (dx * k) / Math.max(1, r.W));
        this.cursor.y = clamp01(this.cursor.y + (dy * k) / Math.max(1, r.H));
      }
      this.last = { x: p.x, y: p.y, t: now };
      v.setLocal(this.cursor.x, this.cursor.y, true);
      if (this.mode === 'trackpad') v.follow(this.cursor.x, this.cursor.y);
      if (v.canInput()) this.sendMove(this.cursor.x, this.cursor.y);
      return;
    }

    if (this.g === 'two' || this.g === 'pinch' || this.g === 'scroll' || this.g === 'pan') {
      if (this.pts.size < 2) return;
      const [a, b] = [...this.pts.values()];
      const d = dist(a, b);
      const cx = (a.x + b.x) / 2;
      const cy = (a.y + b.y) / 2;
      const sr = v.stage.getBoundingClientRect();
      if (this.g === 'two') {
        if (Math.abs(d - this.two.dist) > 28) this.g = 'pinch';
        else if (Math.hypot(cx - this.two.cx, cy - this.two.cy) > 12) this.g = this.mode === 'direct' && v.zoom > 1 ? 'pan' : 'scroll';
      }
      if (this.g === 'pinch') {
        const z = this.two.zoom * (d / Math.max(1, this.two.dist));
        v.zoomAt(z, this.two.cx - sr.left, this.two.cy - sr.top, this.two.rect, cx - sr.left, cy - sr.top);
      } else if (this.g === 'pan') {
        v.panBy(cx - this.two.lastCx, cy - this.two.lastCy);
      } else if (this.g === 'scroll' && v.canInput()) {
        const nat = v.nativeSize();
        const f = Math.min(8, Math.max(1.5, (2.5 * nat.w) / Math.max(1, v.rect.W)));
        this.wheel.x += -(cx - this.two.lastCx) * f;
        this.wheel.y += -(cy - this.two.lastCy) * f;
        if (!this.wheelRaf) this.wheelRaf = requestAnimationFrame(this.flushWheel);
      }
      this.two.lastCx = cx;
      this.two.lastCy = cy;
    }
  };

  private onUp = (e: PointerEvent): void => {
    if (e.pointerType !== 'touch') return;
    if (!this.pts.has(e.pointerId)) return;
    e.preventDefault();
    const v = this.v;
    const now = performance.now();
    const p = this.pts.get(e.pointerId)!;
    this.pts.delete(e.pointerId);
    const left = this.pts.size;

    if (left === 0) {
      if (this.g === 'one') {
        clearTimeout(this.longTimer);
        const moved = Math.hypot(p.x - p.sx, p.y - p.sy) > TAP_SLOP;
        if (!moved && now - this.downAt < TAP_MS + 200) this.click(0);
      } else if (this.g === 'drag') {
        this.flushMove();
        if (v.canInput()) v.send({ t: 'mu', b: 0 });
      } else if (this.g === 'two') {
        // 두(세) 손가락 탭: 움직임 없이 금방 뗌 → 우클릭(세 손가락이면 가운데 클릭)
        if (now - this.two.t < 400) this.click(this.maxPts >= 3 ? 1 : 2);
      } else if (this.g === 'pinch') {
        // 확대 끝: 거의 1배면 원래대로
        if (v.zoom < 1.08) v.resetZoom();
      }
      this.g = 'none';
      this.maxPts = 0;
      v.setLocal(this.cursor.x, this.cursor.y, false);
    } else if (this.g === 'pinch' || this.g === 'scroll' || this.g === 'pan') {
      // 두 손가락 제스처 도중 하나를 떼면, 나머지를 다 뗄 때까지 무시
      this.g = 'ignore';
    }
    // 'two' 는 나머지 손가락이 떨어질 때 탭 판정, 'drag'·'one' 은 그대로 유지
  };

  private onCancel = (e: PointerEvent): void => {
    if (e.pointerType !== 'touch') return;
    this.pts.delete(e.pointerId);
    clearTimeout(this.longTimer);
    if (this.g === 'drag' && this.v.canInput()) this.v.send({ t: 'mu', b: 0 });
    if (!this.pts.size) {
      this.g = 'none';
      this.maxPts = 0;
    } else this.g = 'ignore';
  };

  private click(b: number): void {
    const v = this.v;
    if (!v.canInput()) {
      if (v.viewOnly) v.toastViewOnly();
      return;
    }
    this.sendMove(this.cursor.x, this.cursor.y, true);
    v.send({ t: 'md', b });
    v.send({ t: 'mu', b });
    v.setLocal(this.cursor.x, this.cursor.y, false);
  }

  private sendMove(x: number, y: number, now = false): void {
    this.pendingMove = { x, y };
    if (now) this.flushMove();
    else if (!this.moveRaf) this.moveRaf = requestAnimationFrame(() => this.flushMove());
  }

  private flushMove(): void {
    cancelAnimationFrame(this.moveRaf);
    this.moveRaf = 0;
    const p = this.pendingMove;
    this.pendingMove = null;
    if (p) this.v.send({ t: 'mm', x: Math.round(p.x * 1e5) / 1e5, y: Math.round(p.y * 1e5) / 1e5 });
  }

  private flushWheel = (): void => {
    this.wheelRaf = 0;
    const dx = Math.trunc(this.wheel.x);
    const dy = Math.trunc(this.wheel.y);
    if (!dx && !dy) return;
    this.wheel.x -= dx;
    this.wheel.y -= dy;
    // 스크롤은 커서 위치에서
    this.sendMove(this.cursor.x, this.cursor.y, true);
    this.v.send({ t: 'wh', dx, dy });
  };
}

function dist(a: Pt, b: Pt): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

function clamp01(v: number): number {
  return v < 0 ? 0 : v > 1 ? 1 : v;
}

function vibrate(): void {
  try {
    navigator.vibrate?.(15);
  } catch {
    /* 지원 안 함 */
  }
}

