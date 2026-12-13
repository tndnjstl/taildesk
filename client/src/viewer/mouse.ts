// 데스크톱 마우스: 이동(rAF 로 묶기)·버튼 0~4·휠(120 단위 환산, 미세 스크롤 누적)·포인터 캡처.
import type { Viewer } from './viewer';

/** MouseEvent.buttons 비트 → W3C button 번호 */
const BITS: [number, number][] = [
  [1, 0],
  [2, 2],
  [4, 1],
  [8, 3],
  [16, 4],
];

export class DesktopMouse {
  /** 원격에 눌렀다고 보낸 버튼 비트 */
  private sent = 0;
  private pending: { x: number; y: number } | null = null;
  private moveRaf = 0;
  private wheel = { x: 0, y: 0 };
  private wheelRaf = 0;
  private lastSent = { x: -1, y: -1 };
  /** 원본 크기 모드: 가장자리 자동 스크롤 */
  private edge = { dx: 0, dy: 0 };
  private edgeRaf = 0;
  private lastClient: { x: number; y: number } | null = null;

  constructor(private v: Viewer) {
    const st = v.stage;
    st.addEventListener('pointerdown', this.onPointer);
    st.addEventListener('pointermove', this.onPointer);
    st.addEventListener('pointerup', this.onPointer);
    st.addEventListener('pointercancel', this.onCancel);
    // pointerup 을 놓친 채 캡처가 풀리면(창 밖에서 뗌 등) 눌린 버튼 떼기 — 정상이면 pointerup 뒤라 보낼 게 없다
    st.addEventListener('lostpointercapture', (e) => {
      if (e.pointerType !== 'touch') this.onCancel();
    });
    st.addEventListener('pointerleave', this.onLeave);
    st.addEventListener('wheel', this.onWheel, { passive: false });
    st.addEventListener('contextmenu', (e) => e.preventDefault());
    // 가운데 버튼 자동 스크롤, 뒤로/앞으로 버튼의 페이지 이동 막기
    const stopAux = (e: MouseEvent) => {
      if (e.button === 1 || e.button === 3 || e.button === 4) e.preventDefault();
    };
    st.addEventListener('mousedown', stopAux);
    st.addEventListener('mouseup', stopAux);
    st.addEventListener('auxclick', (e) => e.preventDefault());
    // 드래그로 이미지/글자 끌기 막기
    st.addEventListener('dragstart', (e) => e.preventDefault());
    // 스크롤되면 포인터 아래 원격 위치가 바뀌므로 다시 계산
    st.addEventListener('scroll', () => {
      const c = this.lastClient;
      if (!c) return;
      const p = v.toNorm(c.x, c.y);
      if (p.inside || this.sent) {
        v.setLocal(p.x, p.y, true);
        if (v.canInput()) this.queueMove(p.x, p.y);
      }
    });
  }

  reset(): void {
    this.sent = 0;
    this.pending = null;
    this.wheel = { x: 0, y: 0 };
  }

  private onPointer = (e: PointerEvent): void => {
    if (e.pointerType === 'touch') return; // TouchInput 이 처리
    const v = this.v;
    const p = v.toNorm(e.clientX, e.clientY);
    if (e.type === 'pointerdown') {
      v.focusStage();
      try {
        v.stage.setPointerCapture(e.pointerId);
      } catch {
        /* 무시 */
      }
      e.preventDefault();
    }
    this.lastClient = { x: e.clientX, y: e.clientY };
    this.updateEdge(e.clientX, e.clientY);
    const canInput = v.canInput();
    // 로컬 커서를 바로 그려서 지연 체감 줄이기
    if (p.inside || this.sent) v.setLocal(p.x, p.y, true);
    else v.setLocal(p.x, p.y, false);
    if (!canInput) return;

    if (p.inside || this.sent) this.queueMove(p.x, p.y);

    // 버튼 변화. pointerdown/up 의 e.button 이 바뀐 버튼이다 — e.buttons 를 믿으면 안 된다:
    // WebKit(맥 앱 WKWebView·사파리)은 buttons 를 이벤트가 아니라 '지금 하드웨어 상태'로 채워서, 트랙패드
    // '탭하여 클릭'(실제로 누르지 않고 down/up 이 거의 동시에 옴)이면 pointerdown 의 buttons 가 자주 0 → 클릭이 사라졌다.
    // 그래서 down = 그 버튼 누름, up = 그 버튼 뗌, 이동 중엔 버튼이 바뀐 경우(여러 버튼 동시 누름, e.button ≥ 0)만 반영.
    // 뗌을 놓쳐도 포인터 캡처·pointercancel·lostpointercapture·창 포커스 잃음(releaseAll)이 뗀다.
    const now = nextButtons(this.sent, e);
    if (now !== this.sent) {
      this.flushMove();
      for (const [bit, b] of BITS) {
        const was = (this.sent & bit) !== 0;
        const is = (now & bit) !== 0;
        if (is && !was && p.inside) {
          v.send({ t: 'md', b });
          this.sent |= bit;
        } else if (!is && was) {
          v.send({ t: 'mu', b });
          this.sent &= ~bit;
        }
      }
    }
  };

  private onCancel = (): void => {
    for (const [bit, b] of BITS) if (this.sent & bit) this.v.send({ t: 'mu', b });
    this.sent = 0;
  };

  private onLeave = (e: PointerEvent): void => {
    if (e.pointerType === 'touch') return;
    this.edge = { dx: 0, dy: 0 };
    this.lastClient = null;
    if (!this.sent) this.v.setLocal(this.v.localPos.x, this.v.localPos.y, false);
  };

  private updateEdge(cx: number, cy: number): void {
    const st = this.v.stage;
    if (!st.classList.contains('scroll')) {
      this.edge = { dx: 0, dy: 0 };
      return;
    }
    const r = st.getBoundingClientRect();
    const m = 28;
    const f = (d: number) => (d < m ? (m - Math.max(0, d)) / m : 0);
    this.edge = { dx: f(r.right - cx) - f(cx - r.left), dy: f(r.bottom - cy) - f(cy - r.top) };
    if ((this.edge.dx || this.edge.dy) && !this.edgeRaf) this.edgeRaf = requestAnimationFrame(this.edgeTick);
  }

  private edgeTick = (): void => {
    this.edgeRaf = 0;
    const { dx, dy } = this.edge;
    if (!dx && !dy) return;
    const st = this.v.stage;
    const l = st.scrollLeft;
    const t = st.scrollTop;
    st.scrollLeft += dx * 20;
    st.scrollTop += dy * 20;
    if (st.scrollLeft !== l || st.scrollTop !== t) this.edgeRaf = requestAnimationFrame(this.edgeTick);
  };

  private queueMove(x: number, y: number): void {
    this.pending = { x, y };
    if (!this.moveRaf) this.moveRaf = requestAnimationFrame(() => this.flushMove());
  }

  private flushMove(): void {
    cancelAnimationFrame(this.moveRaf);
    this.moveRaf = 0;
    const p = this.pending;
    this.pending = null;
    if (!p) return;
    // 같은 자리 반복 전송 방지 (1/65536 이하 차이)
    if (Math.abs(p.x - this.lastSent.x) < 1e-5 && Math.abs(p.y - this.lastSent.y) < 1e-5) return;
    this.lastSent = p;
    this.v.send({ t: 'mm', x: round(p.x), y: round(p.y) });
  }

  private onWheel = (e: WheelEvent): void => {
    e.preventDefault();
    const v = this.v;
    if (!v.canInput()) return;
    const p = v.toNorm(e.clientX, e.clientY);
    if (!p.inside && !this.sent) return;
    // 휠 위치로 먼저 이동해 둬야 원격에서 포인터 아래 창이 스크롤된다
    this.queueMove(p.x, p.y);
    // deltaMode: 0 픽셀 / 1 줄 / 2 페이지 → 120 = 한 칸
    const k = e.deltaMode === 1 ? 40 : e.deltaMode === 2 ? 360 : 1.2;
    // Shift+휠 → 가로 스크롤 변환은 하지 않는다 (Shift 가 원격에도 눌려 있으니 원격 앱이 알아서 함)
    this.wheel.x += e.deltaX * k;
    this.wheel.y += e.deltaY * k;
    if (!this.wheelRaf) this.wheelRaf = requestAnimationFrame(this.flushWheel);
  };

  private flushWheel = (): void => {
    this.wheelRaf = 0;
    this.flushMove();
    // 트랙패드 미세 스크롤: 정수 부분만 보내고 나머지는 누적
    const dx = Math.trunc(this.wheel.x);
    const dy = Math.trunc(this.wheel.y);
    if (!dx && !dy) return;
    this.wheel.x -= dx;
    this.wheel.y -= dy;
    this.v.send({ t: 'wh', dx, dy });
  };
}

/** W3C button 번호 → MouseEvent.buttons 비트 (모르는 버튼은 0) */
function bitOf(button: number): number {
  for (const [bit, b] of BITS) if (b === button) return bit;
  return 0;
}

/** 이 포인터 이벤트 뒤의 눌린 버튼 비트 (`sent` = 지금까지 원격에 눌렀다고 보낸 비트) */
export function nextButtons(sent: number, e: { type: string; button: number; buttons: number }): number {
  const bit = bitOf(e.button);
  if (e.type === 'pointerdown') return sent | bit;
  if (e.type === 'pointerup') return sent & ~bit;
  // pointermove: e.button ≥ 0 이면 여러 버튼 동시 누름 중 하나가 바뀐 것 (그 비트만 buttons 로 판단)
  if (bit) return e.buttons & bit ? sent | bit : sent & ~bit;
  return sent;
}

function round(n: number): number {
  return Math.round(n * 100000) / 100000;
}
