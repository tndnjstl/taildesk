// (media) 원격 소리: 에이전트가 보내는 Opus 트랙을 숨은 <audio> 하나로 재생하고, 브라우저 자동재생 정책을 처리한다.
//
// 자동재생 정책:
// - 크롬·엣지·안드로이드: 이 페이지에서 한 번이라도 누른 적이 있으면(대시보드의 '연결' 클릭 포함) 소리 재생을 허용.
// - iOS·맥 사파리: '사용자 동작을 처리하는 중에 play() 를 부른 그 요소'만 허용.
//   → 소리 요소를 페이지에 하나만 두고, 대시보드의 연결 링크를 누르는 순간 빈 MediaStream 으로 미리 play() 해 잠금을 푼다.
//     뷰어가 열리면 같은 요소에 실제 트랙을 붙인다 (잠금 풀린 상태 유지).
// - 그래도 막히면(NotAllowedError, 예: 주소로 바로 연 경우) 다음 누름(클릭·터치·키) 한 번에 다시 play().
// 음소거 순서: iOS 는 음소거로 재생하다 사용자 동작 밖에서 음소거를 풀면 멈추므로, 항상 음소거를 먼저 풀고 play() 한다.
// 소리를 끄면 에이전트에 audio off 를 보내 캡처 자체를 멈춘다 (viewer.ts).

let el: HTMLAudioElement | null = null;
let current: RemoteAudio | null = null;
let volumeOk: boolean | null = null;

function element(): HTMLAudioElement {
  if (el) return el;
  const a = document.createElement('audio');
  a.autoplay = true;
  a.preload = 'auto';
  a.hidden = true;
  // iOS: 전체 화면 플레이어로 가지 않게
  a.setAttribute('playsinline', '');
  a.setAttribute('webkit-playsinline', '');
  a.dataset.taildesk = 'remote-audio';
  document.body.appendChild(a);
  el = a;
  return a;
}

/** 볼륨을 바꿀 수 있는 환경인가 (iOS 사파리는 audio.volume 이 읽기 전용 → 기기 음량 버튼) */
export function volumeSupported(): boolean {
  if (volumeOk !== null) return volumeOk;
  try {
    const a = document.createElement('audio');
    a.volume = 0.5;
    volumeOk = Math.abs(a.volume - 0.5) < 0.01;
  } catch {
    volumeOk = false;
  }
  return volumeOk;
}

/** 사용자 동작 안에서: 아직 아무것도 재생하지 않는 소리 요소를 빈 스트림으로 재생해 자동재생 잠금을 푼다 */
function prime(): void {
  const a = element();
  if (a.srcObject && !a.paused) return;
  if (!a.srcObject) {
    if (typeof MediaStream === 'undefined') return;
    try {
      a.srcObject = new MediaStream();
    } catch {
      return;
    }
  }
  a.muted = false;
  void a.play()?.catch(() => {});
}

function onGesture(e: Event): void {
  const c = current;
  if (c) {
    if (c.needsGesture()) c.apply();
    return;
  }
  // 대시보드: 연결 링크(#/view/…)를 누르는 순간 미리 잠금 해제
  if (e.type === 'click' && e.target instanceof Element && e.target.closest('a[href^="#/view/"]')) prime();
}

// 페이지가 뜰 때 한 번만 건다 (뷰어의 키보드 처리보다 먼저 받도록 window 캡처 단계).
// 이 핸들러는 소리 요소만 다루고 이벤트를 막거나 바꾸지 않는다.
if (typeof window !== 'undefined') {
  for (const t of ['click', 'pointerdown', 'pointerup', 'touchend', 'keydown']) window.addEventListener(t, onGesture, { capture: true, passive: true });
}

/** 뷰어 하나의 원격 소리 */
export class RemoteAudio {
  /** 사용자가 소리를 켜 둠 */
  wanted = false;
  /** 브라우저가 자동재생을 막음 (다음 누름에서 다시 시도) */
  blocked = false;
  private stream: MediaStream | null = null;
  private trying = false;

  constructor(private onChange: () => void) {
    current = this;
  }

  /** 새 연결의 소리 트랙 */
  attach(stream: MediaStream): void {
    const a = element();
    this.stream = stream;
    if (a.srcObject !== stream) a.srcObject = stream;
    this.apply();
  }

  detach(): void {
    if (current === this) current = null;
    this.stream = null;
    const a = element();
    a.pause();
    a.srcObject = null;
    this.blocked = false;
  }

  setWanted(on: boolean): void {
    if (this.wanted === on) return;
    this.wanted = on;
    this.apply();
  }

  /** 0~100 */
  setVolume(v: number): void {
    if (!volumeSupported()) return;
    try {
      element().volume = Math.min(1, Math.max(0, v / 100));
    } catch {
      /* 지원 안 함 */
    }
  }

  /** 트랙이 붙어 있고 실제로 재생 중 */
  get playing(): boolean {
    const a = el;
    return !!a && !!this.stream && this.wanted && !a.paused && !this.blocked;
  }

  /** 사용자 동작이 오면 다시 play() 해야 하나 (막힘, 또는 아직 재생 전) */
  needsGesture(): boolean {
    return this.wanted && (this.blocked || !el || el.paused);
  }

  /** 지금 상태(wanted)에 맞춰 재생/정지. 사용자 동작 안에서 부르면 자동재생 잠금도 풀린다 */
  apply(): void {
    const a = element();
    if (!this.wanted) {
      a.muted = true;
      if (!a.paused) a.pause();
      this.setBlocked(false);
      return;
    }
    a.muted = false;
    if (!this.stream) {
      // 트랙이 오기 전 (사용자 동작 안이면 잠금만 풀어 둠)
      prime();
      return;
    }
    if (a.srcObject !== this.stream) a.srcObject = this.stream;
    if (!a.paused && !this.blocked) return;
    if (this.trying) return;
    this.trying = true;
    let p: Promise<void> | undefined;
    try {
      p = a.play();
    } catch (e) {
      this.trying = false;
      this.setBlocked((e as Error).name === 'NotAllowedError');
      return;
    }
    if (!p) {
      this.trying = false;
      this.setBlocked(a.paused);
      return;
    }
    p.then(
      () => {
        this.trying = false;
        this.setBlocked(false);
      },
      (e: unknown) => {
        this.trying = false;
        // AbortError = 새 트랙이 붙어 다시 로드됨 (곧 다시 apply) → 막힘 아님
        if ((e as Error)?.name === 'NotAllowedError') this.setBlocked(true);
      },
    );
  }

  private setBlocked(b: boolean): void {
    if (this.blocked === b) return;
    this.blocked = b;
    this.onChange();
  }
}
