// 뷰어: 원격 화면 + 입력 + 도구 막대. (#/view/<호스트>[?viewOnly=1])
import { desktopStateText, openModal } from '../dashboard';
import { copyText, h, svg, toast } from '../dom';
import { native } from '../env';
import { I, DEFAULT_CURSOR } from '../icons';
import type { ActionKind, AgentControl, DesktopState, DisplayInfo, HostInfo, InputEvent, MediaStatus, SessionInfo, ClientControl } from '../proto';
import { RemoteSession, type Status } from '../session';
import { onSettings, settings, settingsPanel, touchUiActive, updateSettings } from '../settings';
import { RemoteAudio } from './audio';
import { ChatPanel, type ChatMsg } from './chat';
import { ClipImages } from './clipimage';
import { FileManager } from './fileman';
import { FileUploader } from './files';
import { FsClient } from './fsclient';
import { SessionRecorder } from './recorder';
import { DesktopKeyboard } from './keyboard';
import { DesktopMouse } from './mouse';
import { SoftKeys } from './softkeys';
import { Toolbar } from './toolbar';
import { TouchInput } from './touch';

export interface CursorShape {
  url: string;
  hx: number;
  hy: number;
  w: number;
  h: number;
  /** 원격 물리 픽셀 기준 크기인가 (기본 화살표는 아님) */
  remote: boolean;
}

export interface Quality {
  maxBitrate: number;
  maxFps: number;
  scale: number;
  /** 자동 화질 (maxBitrate·maxFps 는 상한) */
  auto: boolean;
}

/** (media) 도구 막대 소리 버튼 상태 */
export interface AudioUi {
  /** 에이전트가 소리 트랙을 보냄 (구버전이면 버튼 숨김) */
  shown: boolean;
  /** 원격 PC 가 소리를 보낼 수 있음 */
  available: boolean;
  on: boolean;
  /** 브라우저가 자동재생을 막음 → 화면을 한 번 누르면 재생 */
  blocked: boolean;
  why: string;
}

export interface Stats {
  fps: number;
  kbps: number;
  width: number;
  height: number;
  rtt: number;
  iceRtt: number;
  lost: number;
  decodeMs: number;
  jitterMs: number;
  framesDecoded: number;
  path: string;
  codec: string;
  /** (media) 소리 수신 kbps·레벨(0~1)·손실 패킷 */
  audioKbps: number;
  audioLevel: number;
  audioLost: number;
}

const KEEP_LOCAL_MS = 400;

export function mountViewer(root: HTMLElement, key: string, viewOnly: boolean): () => void {
  const v = new Viewer(root, key, viewOnly);
  // 개발 서버에서만: 콘솔·자동 시험용
  if (import.meta.env.DEV) (window as unknown as { __td?: Viewer }).__td = v;
  return () => v.destroy();
}

export class Viewer {
  readonly el: HTMLElement;
  readonly stage: HTMLElement;
  readonly surface: HTMLElement;
  readonly video: HTMLVideoElement;
  readonly cursorImg: HTMLImageElement;
  /** 연결이 끊긴 동안 보여 줄 마지막 화면 */
  private readonly frozen: HTMLCanvasElement;
  private readonly overlay: HTMLElement;
  private readonly badges: HTMLElement;
  readonly statsEl: HTMLElement;
  private readonly dropZone: HTMLElement;

  readonly session: RemoteSession;
  hostInfo: HostInfo | null = null;
  displays: DisplayInfo[] = [];
  currentDisplay = 0;
  sessions: SessionInfo[] = [];
  selfId = '';
  dstate: DesktopState | null = null;
  quality: Quality | null = null;
  /** (media) 에이전트의 인코딩·소리 상태 */
  media: MediaStatus | null = null;
  /** (media) 원격 PC 가 소리를 보낼 수 있나 (모르면 null) */
  audioAvailable: boolean | null = null;
  readonly audio: RemoteAudio;
  /** 이번 control 채널로 보낸 audio on/off (null = 아직) */
  private audioSent: boolean | null = null;
  viewOnly: boolean;
  remoteClip = '';
  remoteClipUnread = false;
  /** 에이전트가 알려 준 추가 기능 ("fs" | "chat" | "actions" | "clipImage"). 구 에이전트는 비어 있음 */
  features = new Set<string>();
  /** 원격 PC 물리 입력 차단 상태 */
  inputBlocked: { by: string } | null = null;
  private lastSentClip = '';
  private lastClipToast = 0;

  private cursors = new Map<string, CursorShape>();
  cursor: CursorShape | null = null;
  remotePos = { x: 0.5, y: 0.5, vis: true };
  localPos = { x: 0.5, y: 0.5 };
  /** 로컬 포인터가 화면 위에서 움직이는 중 (원격 cpos 대신 로컬 위치로 커서를 그림) */
  localActive = false;
  lastLocal = 0;
  private localExpiry = 0;

  /** 화면 안 표면 위치 (stage 좌표, CSS px) */
  rect = { L: 0, T: 0, W: 0, H: 0 };
  zoom = 1;
  private panL = 0;
  private panT = 0;

  touchUi: boolean;
  stats: Stats = { fps: 0, kbps: 0, width: 0, height: 0, rtt: 0, iceRtt: 0, lost: 0, decodeMs: 0, jitterMs: 0, framesDecoded: 0, path: '', codec: '', audioKbps: 0, audioLevel: 0, audioLost: 0 };
  private prevBytes = 0;
  private prevAudioBytes = 0;
  private prevAudioAt = 0;
  private prevStatsAt = 0;
  private gotFrame = false;
  private lastKfReq = 0;
  private connectedAt = 0;

  private holdDepth = 0;
  private holdQueue: InputEvent[] = [];

  readonly keyboard: DesktopKeyboard;
  readonly mouse: DesktopMouse;
  readonly touch: TouchInput;
  readonly softkeys: SoftKeys;
  readonly toolbar: Toolbar;
  readonly files: FileUploader;
  readonly fs: FsClient;
  readonly fileman: FileManager;
  readonly chat: ChatPanel;
  readonly recorder: SessionRecorder;
  readonly clipImages: ClipImages;

  private timers: number[] = [];
  private cleanups: (() => void)[] = [];
  private drawRaf = 0;
  private wakeLock: { release(): Promise<void> } | null = null;
  private destroyed = false;

  constructor(
    readonly root: HTMLElement,
    readonly key: string,
    viewOnly: boolean,
  ) {
    this.viewOnly = viewOnly;
    this.touchUi = touchUiActive();

    this.video = h('video', { autoplay: true, playsInline: true, muted: true, disablePictureInPicture: true }) as HTMLVideoElement;
    this.video.muted = true;
    this.video.setAttribute('playsinline', '');
    this.video.setAttribute('muted', '');
    this.cursorImg = h('img.rcursor', { alt: '', draggable: false, src: DEFAULT_CURSOR }) as HTMLImageElement;
    this.frozen = h('canvas.frozen', { hidden: true }) as HTMLCanvasElement;
    this.surface = h('div.surface', null, this.video, this.frozen, this.cursorImg);
    this.stage = h('div.stage', { tabindex: '0', 'aria-label': '원격 화면 — 클릭하면 키보드·마우스가 원격 PC 로 갑니다' }, this.surface);
    this.overlay = h('div.overlay');
    this.badges = h('div.badges');
    this.statsEl = h('div.stats', { hidden: true });
    this.dropZone = h('div.dropzone', { hidden: true }, h('div.dropzone-box', null, svg(I.upload, 'ic big'), h('div', null, '여기에 놓으면 원격 PC 의 다운로드 폴더로 보냅니다')));
    this.el = h('div.viewer', null, this.stage, this.badges, this.statsEl, this.overlay, this.dropZone);
    root.replaceChildren(this.el);

    this.audio = new RemoteAudio(() => this.toolbar?.update());
    this.audio.setVolume(settings().audioVolume);
    this.audio.setWanted(settings().audioOn);

    this.session = new RemoteSession(key, viewOnly, {
      status: (s, d) => this.onStatus(s, d),
      welcome: (w) => this.onWelcome(w.host, w.you),
      control: (m) => this.onControl(m),
      stream: (s) => this.onStream(s),
      audio: (s) => this.audio.attach(s),
      ready: () => this.onReady(),
      rtt: (ms) => {
        this.stats.rtt = ms;
        this.toolbar?.updateRtt();
      },
      error: (msg) => toast(`원격 PC: ${msg}`, { level: 'error' }),
      closing: () => this.freezeFrame(),
      fs: (d) => this.fs.onMessage(d),
      fsState: (open) => this.fs.setOpen(open),
    });

    this.fs = new FsClient(this.session);
    this.files = new FileUploader(this);
    this.recorder = new SessionRecorder(this);
    this.clipImages = new ClipImages(this);
    // 도구 막대가 처음 그릴 때 상태를 읽으므로 옆 패널을 먼저 만든다
    this.fileman = new FileManager(this);
    this.chat = new ChatPanel(this);
    this.toolbar = new Toolbar(this);
    this.el.append(this.fileman.el, this.chat.el);
    this.keyboard = new DesktopKeyboard(this);
    this.mouse = new DesktopMouse(this);
    this.touch = new TouchInput(this);
    this.softkeys = new SoftKeys(this);

    this.el.classList.toggle('touch-ui', this.touchUi);
    this.applyViewOnlyClass();

    // 레이아웃
    const ro = new ResizeObserver(() => this.layout());
    ro.observe(this.stage);
    this.cleanups.push(() => ro.disconnect());
    this.video.addEventListener('resize', () => this.layout());
    this.video.addEventListener('loadedmetadata', () => {
      this.layout();
      void this.video.play().catch(() => {});
    });
    const vv = window.visualViewport;
    if (vv) {
      const onVv = () => this.layout();
      vv.addEventListener('resize', onVv);
      this.cleanups.push(() => vv.removeEventListener('resize', onVv));
    }

    // 드래그&드롭 파일
    this.setupDrop();

    // 탭 숨김·창 포커스 잃음 → 모두 떼기
    const onVis = () => {
      if (document.hidden) this.releaseAll();
      else {
        // 돌아왔을 때 (OS 가 앱을 재워) 연결이 끊겨 있었으면 3초 기다리지 말고 바로 다시 연결
        if (this.session.status === 'reconnecting') this.session.reconnectNow();
        this.requestKeyframe();
        void this.acquireWakeLock();
        void this.pullNativeClipboard();
      }
    };
    document.addEventListener('visibilitychange', onVis);
    this.cleanups.push(() => document.removeEventListener('visibilitychange', onVis));
    const onBlur = () => this.releaseAll();
    window.addEventListener('blur', onBlur);
    this.cleanups.push(() => window.removeEventListener('blur', onBlur));
    const onFocus = () => void this.pullNativeClipboard();
    window.addEventListener('focus', onFocus);
    this.cleanups.push(() => window.removeEventListener('focus', onFocus));

    // 붙여넣기 이벤트 → 원격 클립보드
    const onPaste = (e: ClipboardEvent) => {
      if (isTextField(e.target)) return;
      if (e.target instanceof Element && e.target.closest('.side-panel, .modal-wrap')) return;
      const text = e.clipboardData?.getData('text/plain') || '';
      // 글 없이 이미지만 붙여넣음 → 원격 클립보드 이미지로
      if (!text && this.features.has('clipImage')) {
        const img = Array.from(e.clipboardData?.files || []).find((f) => f.type.startsWith('image/'));
        if (img) {
          e.preventDefault();
          void this.clipImages.send(img);
          return;
        }
      }
      this.keyboard.onPaste(text);
      if (text) e.preventDefault();
    };
    document.addEventListener('paste', onPaste, true);
    this.cleanups.push(() => document.removeEventListener('paste', onPaste, true));

    // 페이지 닫힘 → bye, 뒤로/앞으로 캐시(bfcache)에서 돌아오면 다시 연결
    const onHide = () => this.session.stop();
    const onShow = (e: PageTransitionEvent) => {
      if (e.persisted) this.session.reconnectNow();
    };
    window.addEventListener('pagehide', onHide);
    window.addEventListener('pageshow', onShow);
    this.cleanups.push(() => {
      window.removeEventListener('pagehide', onHide);
      window.removeEventListener('pageshow', onShow);
    });

    this.cleanups.push(
      onSettings((s) => {
        const tu = touchUiActive();
        if (tu !== this.touchUi) {
          this.touchUi = tu;
          this.el.classList.toggle('touch-ui', tu);
          this.softkeys.refresh();
        }
        this.statsEl.hidden = !s.showStats;
        this.syncAudio();
        this.layout();
        this.toolbar.update();
      }),
    );
    this.statsEl.hidden = !settings().showStats;

    this.timers.push(
      window.setInterval(() => {
        void this.pollStats();
        if (this.recorder.active) this.renderRecBadge();
      }, 1000),
    );

    document.title = `${key} — TailDesk`;
    this.renderOverlay('connecting', '연결하는 중…');
    this.session.start();
    this.layout();
    this.stage.focus({ preventScroll: true });
  }

  destroy(): void {
    if (this.destroyed) return;
    this.destroyed = true;
    this.releaseAll();
    this.recorder.stop();
    this.session.stop();
    for (const t of this.timers) clearInterval(t);
    for (const c of this.cleanups) c();
    this.keyboard.destroy();
    this.toolbar.destroy();
    this.softkeys.destroy();
    this.touch.destroy();
    this.files.destroy();
    this.fileman.destroy();
    this.clipImages.destroy();
    cancelAnimationFrame(this.drawRaf);
    void this.wakeLock?.release().catch(() => {});
    if (document.fullscreenElement) void document.exitFullscreen().catch(() => {});
    this.video.srcObject = null;
    this.audio.detach();
  }

  // ── 입력 송신 ─────────────────────────────────────────────

  canInput(): boolean {
    return !this.viewOnly && this.session.channelsOpen;
  }

  /** 입력 보내기 (보기 전용이면 버림, hold 중이면 줄 세움) */
  send(ev: InputEvent): void {
    // 보기 전용이면 rel 도 보내지 않음 (원격 콘솔 사용자의 키에 영향 주지 않게)
    if (this.viewOnly) return;
    if (this.holdDepth > 0 && ev.t !== 'rel') {
      this.holdQueue.push(ev);
      return;
    }
    this.session.sendInput(ev);
  }

  control(m: ClientControl): boolean {
    return this.session.sendControl(m);
  }

  /** 클립보드를 먼저 보내고 키를 나중에 보내야 할 때: hold → (clip 보내기) → release */
  hold(): void {
    this.holdDepth++;
  }

  release(): void {
    if (this.holdDepth === 0) return;
    this.holdDepth--;
    if (this.holdDepth === 0) {
      for (const ev of this.holdQueue.splice(0)) this.session.sendInput(ev);
    }
  }

  /** 키 조합 누르고 떼기 (특수키 메뉴) */
  combo(codes: string[]): void {
    if (!this.canInput()) {
      this.toastViewOnly();
      return;
    }
    for (const c of codes) this.send({ t: 'kd', c });
    for (const c of [...codes].reverse()) this.send({ t: 'ku', c });
    this.focusStage();
  }

  sas(): void {
    if (!this.canInput()) {
      this.toastViewOnly();
      return;
    }
    this.send({ t: 'sas' });
  }

  releaseAll(): void {
    this.keyboard?.reset();
    this.mouse?.reset();
    this.softkeys?.resetModifiers();
    if (this.session?.channelsOpen && !this.viewOnly) this.session.sendInput({ t: 'rel' });
  }

  toastViewOnly(): void {
    toast(this.viewOnly ? '보기 전용 상태입니다. 도구 막대의 눈 아이콘으로 조작을 켤 수 있습니다.' : '아직 연결되지 않았습니다.', { level: 'warn' });
  }

  focusStage(): void {
    if (document.activeElement !== this.stage && !this.softkeys.imeFocused()) this.stage.focus({ preventScroll: true });
  }

  // ── 클립보드 ─────────────────────────────────────────────

  /** 로컬 → 원격 클립보드 */
  sendClip(text: string, force = false): boolean {
    if (!text) return false;
    if (!force && (text === this.remoteClip || text === this.lastSentClip)) return false;
    if (this.viewOnly) return false;
    if (this.control({ t: 'clip', text })) {
      this.lastSentClip = text;
      this.remoteClip = text;
      return true;
    }
    return false;
  }

  /** 앱(네이티브 다리)이면 창에 돌아올 때 로컬 클립보드를 원격에 맞춰 둔다 */
  private async pullNativeClipboard(): Promise<void> {
    const n = native();
    if (!n || !settings().clipboardSync || !this.canInput()) return;
    try {
      const t = await n.clipboardRead();
      if (t) this.sendClip(t);
    } catch {
      /* 무시 */
    }
  }

  private async onRemoteClip(text: string): Promise<void> {
    this.remoteClip = text;
    this.lastSentClip = text;
    if (!text) return;
    let synced = false;
    if (settings().clipboardSync) {
      const n = native();
      try {
        if (n) {
          await n.clipboardWrite(text);
          synced = true;
        } else if (navigator.clipboard && window.isSecureContext && document.hasFocus() && canWriteClipboardSilently()) {
          await navigator.clipboard.writeText(text);
          synced = true;
        }
      } catch {
        synced = false;
      }
    }
    this.remoteClipUnread = !synced;
    this.toolbar.update();
    if (!synced && settings().clipboardSync && Date.now() - this.lastClipToast > 8000) {
      this.lastClipToast = Date.now();
      toast('원격 PC 에서 복사한 내용이 있습니다', {
        action: {
          label: '여기에 복사',
          run: async () => {
            const ok = await copyText(this.remoteClip);
            this.remoteClipUnread = !ok;
            this.toolbar.update();
            toast(ok ? '복사했습니다' : '복사하지 못했습니다 — 클립보드 패널에서 직접 선택해 복사해 주세요', { level: ok ? 'ok' : 'warn' });
          },
        },
      });
    }
  }

  // ── 세션 이벤트 ───────────────────────────────────────────

  private onStatus(s: Status, detail: string): void {
    if (s === 'connected') {
      this.connectedAt = performance.now();
      void this.acquireWakeLock();
    }
    if (s !== 'connected') this.gotFrame = false;
    if (s === 'reconnecting' || s === 'kicked') {
      this.audioSent = null;
      this.keyboard.reset();
      this.mouse.reset();
      this.softkeys.resetModifiers();
      this.files.onDisconnected();
    }
    this.renderOverlay(s, detail);
    this.toolbar.update();
    this.scheduleDraw();
  }

  private onWelcome(host: HostInfo, you: SessionInfo): void {
    this.hostInfo = host;
    this.displays = host.displays || [];
    this.currentDisplay = host.currentDisplay;
    this.sessions = host.sessions || [];
    this.selfId = you.id;
    this.chat.setSelf(you.id);
    // 차단 상태는 접속 때 다시 알려 준다 (켜져 있을 때만)
    this.inputBlocked = null;
    this.dstate = host.state;
    if (host.media) {
      this.media = host.media;
      this.audioAvailable = host.media.audio;
    }
    this.viewOnly = you.viewOnly;
    this.session.viewOnly = you.viewOnly;
    document.title = `${host.name || this.key} — TailDesk`;
    this.applyViewOnlyClass();
    this.renderBadges();
    this.toolbar.update();
    this.layout();
  }

  private onReady(): void {
    // 이전에 붙여넣은 것 등은 다시 보내지 않음. 첫 프레임이 안 오면 키프레임 요청
    this.requestKeyframe(true);
    // (media) 소리: 새 control 채널마다 다시 알린다 (기본 켬)
    this.audioSent = null;
    this.syncAudio();
    this.toolbar.update();
  }

  // ── 소리 (media) ─────────────────────────────────────────

  /** 설정(audioOn·audioVolume)을 재생 요소와 에이전트에 맞춘다. 같은 값은 다시 보내지 않음 */
  private syncAudio(): void {
    const s = settings();
    this.audio.setVolume(s.audioVolume);
    this.audio.setWanted(s.audioOn);
    if (!this.session.offerHasAudio || !this.session.channelsOpen || this.audioSent === s.audioOn) return;
    if (this.control({ t: 'audio', on: s.audioOn })) this.audioSent = s.audioOn;
  }

  /** 소리 켜기/끄기 (도구 막대 버튼 — 사용자 동작 안이라 자동재생 잠금도 같이 풀림) */
  setAudio(on: boolean): void {
    if (on && this.audioAvailable === false) {
      toast(this.audioUi().why || '원격 PC 가 소리를 보낼 수 없습니다', { level: 'warn' });
      return;
    }
    updateSettings({ audioOn: on });
    // 이미 켜져 있었는데 막혀 있던 경우 (같은 값이라 설정 리스너가 아무것도 안 함)
    if (on) this.audio.apply();
  }

  audioUi(): AudioUi {
    const shown = this.session.offerHasAudio;
    const available = this.audioAvailable !== false;
    const on = settings().audioOn;
    const src = this.media?.audioSource || '';
    let why = '';
    if (!available) why = `원격 PC 가 소리를 보낼 수 없습니다${src ? ` (${src})` : ''}`;
    else if (on && this.audio.blocked) why = '브라우저가 소리 재생을 막았습니다 — 화면을 한 번 누르면 들립니다';
    else why = on ? `소리 끄기${src ? ` — ${src}` : ''}` : '소리 켜기';
    return { shown, available, on: on && available, blocked: on && available && this.audio.blocked, why };
  }

  private onStream(stream: MediaStream): void {
    if (this.video.srcObject !== stream) this.video.srcObject = stream;
    void this.video.play().catch(() => {});
  }

  private onControl(m: AgentControl): void {
    switch (m.t) {
      case 'displays':
        this.displays = m.list;
        this.currentDisplay = m.current;
        this.toolbar.update();
        this.layout();
        break;
      case 'cursor': {
        const shape: CursorShape = { url: `data:image/png;base64,${m.png}`, hx: m.hx, hy: m.hy, w: m.w, h: m.h, remote: true };
        this.cursors.set(m.id, shape);
        this.setCursor(shape);
        break;
      }
      case 'cursorId': {
        const shape = this.cursors.get(m.id);
        if (shape) this.setCursor(shape);
        break;
      }
      case 'cpos':
        this.remotePos = { x: m.x, y: m.y, vis: m.vis };
        this.scheduleDraw();
        break;
      case 'clip':
        void this.onRemoteClip(m.text);
        break;
      case 'sessions': {
        const before = new Set(this.sessions.map((s) => s.id));
        this.sessions = m.list;
        this.selfId = m.selfId || this.selfId;
        // 새로 붙은 사람 알림 (나 제외)
        if (before.size) {
          for (const s of m.list) {
            if (!before.has(s.id) && s.id !== this.selfId) {
              const who = s.kind === 'ai' ? `AI(${s.device || s.addr})` : `${s.device || s.addr}${s.user ? ` (${s.user})` : ''}`;
              toast(`${who} 에서 이 PC 에 새로 연결했습니다${s.viewOnly ? ' (보기 전용)' : ''}`, { level: 'info' });
            }
          }
        }
        this.toolbar.update();
        break;
      }
      case 'state':
        this.dstate = m.state;
        this.renderBadges();
        this.renderOverlay(this.session.status, '');
        break;
      case 'quality':
        this.quality = { maxBitrate: m.maxBitrate, maxFps: m.maxFps, scale: m.scale, auto: !!m.auto };
        this.toolbar.update();
        break;
      case 'audio':
        this.audioAvailable = m.available;
        this.toolbar.update();
        break;
      case 'media': {
        const { t: _t, ...media } = m;
        this.media = media;
        if (this.audioAvailable === null) this.audioAvailable = media.audio;
        this.toolbar.update();
        if (!this.statsEl.hidden) this.renderStats();
        break;
      }
      case 'viewOnly':
        this.viewOnly = m.on;
        this.session.viewOnly = m.on;
        if (m.on) this.releaseAll();
        this.applyViewOnlyClass();
        this.toolbar.update();
        this.fileman.refreshUi();
        break;
      case 'notice':
        toast(m.text, { level: m.level === 'warn' ? 'warn' : m.level === 'error' ? 'error' : 'info' });
        break;
      case 'fileStatus':
        this.files.onStatus(m);
        break;
      case 'pong':
        break;
      case 'features':
        this.features = new Set(m.list || []);
        // 바로 뒤에 오는 채팅은 지난 기록
        this.chat.onReady();
        this.toolbar.update();
        break;
      case 'chat':
        this.chat.onMessage(m as ChatMsg);
        break;
      case 'clipImage':
        this.clipImages.onNotice(m);
        break;
      case 'inputBlocked': {
        const was = !!this.inputBlocked;
        this.inputBlocked = m.on ? { by: m.by || '' } : null;
        if (m.on && !was) toast(`원격 PC 의 키보드·마우스 입력을 막았습니다${m.by ? ` (${m.by})` : ''}`, { level: 'warn', ms: 5000 });
        else if (!m.on && was) toast('원격 PC 의 입력 차단이 풀렸습니다', { level: 'info' });
        this.renderBadges();
        this.toolbar.update();
        break;
      }
    }
  }

  /** 녹화할 스트림: 받은 영상 + 소리 트랙 */
  recordStream(): MediaStream | null {
    const src = this.video.srcObject as MediaStream | null;
    const tracks = new Map<string, MediaStreamTrack>();
    for (const t of src?.getTracks() || []) if (t.readyState === 'live') tracks.set(t.id, t);
    for (const r of this.session.pc?.getReceivers() || []) {
      const t = r.track;
      if (t && t.kind === 'audio' && t.readyState === 'live') tracks.set(t.id, t);
    }
    if (!tracks.size) return null;
    return new MediaStream([...tracks.values()]);
  }

  renderRecBadge(): void {
    this.renderBadges();
  }

  /** 원격 동작 요청 (결과는 notice 로 온다) */
  action(a: ActionKind): boolean {
    if (this.viewOnly) {
      this.toastViewOnly();
      return false;
    }
    if (!this.control({ t: 'action', action: a })) {
      toast('연결되지 않아 보내지 못했습니다', { level: 'warn' });
      return false;
    }
    return true;
  }

  private applyViewOnlyClass(): void {
    this.el.classList.toggle('view-only', this.viewOnly);
    this.scheduleDraw();
  }

  /** 연결이 끊기기 직전 화면을 캔버스에 붙잡아 둔다 (재연결 중에도 흐리게 보이도록) */
  private freezeFrame(): void {
    const vw = this.video.videoWidth;
    const vh = this.video.videoHeight;
    if (!vw || !vh || !this.gotFrame) return;
    try {
      this.frozen.width = vw;
      this.frozen.height = vh;
      this.frozen.getContext('2d')?.drawImage(this.video, 0, 0, vw, vh);
      this.frozen.hidden = false;
    } catch {
      /* 무시 */
    }
  }

  // ── 키프레임·통계 ─────────────────────────────────────────

  requestKeyframe(force = false): void {
    const now = performance.now();
    if (!force && now - this.lastKfReq < 1500) return;
    this.lastKfReq = now;
    this.control({ t: 'kf' });
  }

  private async pollStats(): Promise<void> {
    const pc = this.session.pc;
    if (!pc || this.session.status !== 'connected') return;
    let report: RTCStatsReport;
    try {
      report = await pc.getStats();
    } catch {
      return;
    }
    const now = performance.now();
    let inbound: Record<string, number | string> | null = null;
    let audioIn: Record<string, number | string> | null = null;
    let pair: Record<string, number | string> | null = null;
    const byId = new Map<string, Record<string, number | string>>();
    report.forEach((r: Record<string, number | string>) => {
      byId.set(r.id as string, r);
      if (r.type === 'inbound-rtp' && r.kind === 'video') inbound = r;
      if (r.type === 'inbound-rtp' && r.kind === 'audio') audioIn = r;
      if (r.type === 'candidate-pair' && (r.nominated || r.selected) && r.state === 'succeeded') pair = r;
    });
    const st = this.stats;
    if (inbound) {
      const ib = inbound as Record<string, number | string>;
      const bytes = Number(ib.bytesReceived || 0);
      if (this.prevStatsAt) st.kbps = Math.max(0, ((bytes - this.prevBytes) * 8) / (now - this.prevStatsAt));
      this.prevBytes = bytes;
      this.prevStatsAt = now;
      const fd = Number(ib.framesDecoded || 0);
      st.fps = Number(ib.framesPerSecond || 0);
      st.width = Number(ib.frameWidth || 0);
      st.height = Number(ib.frameHeight || 0);
      st.lost = Number(ib.packetsLost || 0);
      const td = Number(ib.totalDecodeTime || 0);
      st.decodeMs = fd ? (td / fd) * 1000 : 0;
      const jb = Number(ib.jitterBufferDelay || 0);
      const jc = Number(ib.jitterBufferEmittedCount || 0);
      st.jitterMs = jc ? (jb / jc) * 1000 : 0;
      if (fd > 0 && !this.gotFrame) {
        this.gotFrame = true;
        this.frozen.hidden = true;
        this.renderOverlay(this.session.status, '');
      }
      st.framesDecoded = fd;
      const codec = ib.codecId ? byId.get(String(ib.codecId)) : undefined;
      st.codec = codec ? String(codec.mimeType || '').replace('video/', '') : '';
    }
    if (audioIn) {
      const ai = audioIn as Record<string, number | string>;
      const bytes = Number(ai.bytesReceived || 0);
      if (this.prevAudioAt) st.audioKbps = Math.max(0, ((bytes - this.prevAudioBytes) * 8) / (now - this.prevAudioAt));
      this.prevAudioBytes = bytes;
      this.prevAudioAt = now;
      st.audioLevel = Number(ai.audioLevel || 0);
      st.audioLost = Number(ai.packetsLost || 0);
    }
    if (pair) {
      const p = pair as Record<string, number | string>;
      st.iceRtt = Number(p.currentRoundTripTime || 0) * 1000;
      const remote = byId.get(String(p.remoteCandidateId));
      const local = byId.get(String(p.localCandidateId));
      st.path = remote ? `${remote.address || remote.ip || '?'}:${remote.port} (${local?.candidateType || '?'}→${remote.candidateType || '?'})` : '';
    }
    // 첫 화면이 안 오면 키프레임 다시 요청
    if (!this.gotFrame && now - this.connectedAt > 2000) this.requestKeyframe();
    if (!this.statsEl.hidden) this.renderStats();
    if (!this.gotFrame || this.session.status !== 'connected') this.renderOverlay(this.session.status, '');
  }

  private renderStats(): void {
    const s = this.stats;
    const q = this.quality;
    const m = this.media;
    const au = this.audioUi();
    const audioText = !au.shown ? '-' : !au.available ? '없음' : !au.on ? '꺼짐' : au.blocked ? '재생 막힘 (화면을 누르세요)' : `${s.audioKbps.toFixed(0)} kbps · 레벨 ${Math.round(s.audioLevel * 100)}%${s.audioLost ? ` · 손실 ${s.audioLost}` : ''}`;
    const lines: [string, string][] = [
      ['해상도', s.width ? `${s.width}×${s.height}` : '-'],
      ['FPS', s.fps ? s.fps.toFixed(0) : '0'],
      ['비트레이트', `${(s.kbps / 1000).toFixed(2)} Mbps`],
      ['RTT', `${s.rtt.toFixed(0)} ms${s.iceRtt ? ` (ICE ${s.iceRtt.toFixed(0)})` : ''}`],
      ['디코드', `${s.decodeMs.toFixed(1)} ms`],
      ['지터버퍼', `${s.jitterMs.toFixed(0)} ms`],
      ['손실 패킷', String(s.lost)],
      ['코덱', s.codec || '-'],
      ['설정 품질', q ? `${q.auto ? '자동 · 최대 ' : ''}${(q.maxBitrate / 1e6).toFixed(1)}M · ${q.maxFps}fps · ×${q.scale}` : '-'],
      ['목표', m && m.targetBitrate ? `${Math.round(m.targetBitrate / 1000)} kbps · ${m.targetFps}fps${m.auto ? ' (자동)' : ''}` : '-'],
      ['인코더', m && m.videoEncoder ? `${m.videoEncoder} (${m.hardware ? '하드웨어' : '소프트웨어'})` : '-'],
      ['망 손실·RTT', m ? `${(m.loss * 100).toFixed(1)}% · ${m.rttMs} ms (RTCP)` : '-'],
      ['소리', audioText],
      ['경로', s.path || '-'],
    ];
    this.statsEl.replaceChildren(...lines.map(([k, v]) => h('div.st', null, h('span.k', null, k), h('span.v', null, v))));
  }

  // ── 오버레이·배지 ─────────────────────────────────────────

  private renderOverlay(s: Status, detail: string): void {
    const name = this.hostInfo?.name || this.key;
    const back = () => h('a.btn.ghost', { href: '#/' }, svg(I.chevronLeft), h('span', null, '대시보드'));
    let box: HTMLElement | null = null;
    if (s === 'connecting') {
      box = h('div.ov-box', null, h('div.spinner'), h('div.ov-title', null, `${name} 에 연결하는 중`), h('div.ov-detail', null, detail || ''), h('div.ov-actions', null, back()));
    } else if (s === 'reconnecting') {
      const n = this.session.attempts;
      box = h(
        'div.ov-box',
        null,
        h('div.spinner'),
        h('div.ov-title', null, this.session.everConnected ? '연결이 끊겼습니다 — 다시 연결하는 중' : `${name} 에 연결할 수 없습니다`),
        h('div.ov-detail', null, `${detail || ''}${n ? ` · 3초마다 다시 시도 (${n}번째)` : ''}`),
        !this.session.everConnected && h('div.ov-hint', null, 'PC 가 켜져 있는지, TailDesk 에이전트가 실행 중인지, 이 기기가 테일넷에 연결돼 있는지 확인해 주세요.'),
        h('div.ov-actions', null, h('button.btn.primary', { onclick: () => this.session.reconnectNow() }, svg(I.refresh), h('span', null, '지금 다시 시도')), back()),
      );
    } else if (s === 'kicked') {
      box = h(
        'div.ov-box',
        null,
        svg(I.power, 'ic big bad'),
        h('div.ov-title', null, '연결이 끊겼습니다'),
        h('div.ov-detail', null, detail || this.session.kickedReason),
        h('div.ov-hint', null, '자동으로 다시 연결하지 않습니다.'),
        h('div.ov-actions', null, h('button.btn.primary', { onclick: () => this.session.reconnectNow() }, svg(I.refresh), h('span', null, '다시 연결')), back()),
      );
    } else if (s === 'connected' && this.dstate && !this.dstate.capturing) {
      box = h(
        'div.ov-box.small',
        null,
        svg(I.alert, 'ic big warn'),
        h('div.ov-title', null, '원격 PC 가 화면을 보내지 못하고 있습니다'),
        h('div.ov-detail', null, '로그인 화면 전환 중이거나 화면 캡처 권한·드라이버 문제일 수 있습니다. 잠시 기다려 주세요.'),
      );
    } else if (s === 'connected' && !this.gotFrame) {
      box = h('div.ov-box.small', null, h('div.spinner'), h('div.ov-title', null, '화면을 기다리는 중…'));
    }
    this.overlay.replaceChildren(...(box ? [box] : []));
    this.overlay.hidden = !box;
    this.el.classList.toggle('dim', s !== 'connected');
  }

  private renderBadges(): void {
    const st = this.dstate;
    const items: HTMLElement[] = [];
    if (st) {
      const ds = desktopStateText(st);
      if (ds.warn || st.desktop === 'screensaver') items.push(h('span.vbadge.warn', null, svg(ds.icon), ds.text));
    }
    if (this.recorder?.active) {
      items.push(
        h(
          'button.vbadge.rec',
          { type: 'button', title: '녹화 멈추고 저장', onclick: () => this.recorder.stop() },
          h('span.rec-dot'),
          `녹화 중 ${this.recorder.elapsedText()}`,
          h('span.rec-stop', null, '멈추기'),
        ),
      );
    }
    if (this.inputBlocked) {
      items.push(
        h(
          'span.vbadge.blocked',
          { title: this.hostInfo?.os === 'windows' ? '원격 PC 에서 Ctrl+Alt+Del 을 누르면 풀립니다' : '' },
          svg(I.ban),
          `원격 입력 차단 중${this.inputBlocked.by ? ` · ${this.inputBlocked.by}` : ''}`,
          !this.viewOnly && h('button.vbadge-act', { type: 'button', onclick: () => this.action('unblockInput') }, '풀기'),
        ),
      );
    }
    this.badges.replaceChildren(...items);
  }

  // ── 레이아웃·줌 ───────────────────────────────────────────

  /** 원격 화면 원본 크기 (물리 픽셀) */
  nativeSize(): { w: number; h: number } {
    const d = this.displays.find((x) => x.id === this.currentDisplay);
    if (d && d.width && d.height) return { w: d.width, h: d.height };
    if (this.video.videoWidth) return { w: this.video.videoWidth, h: this.video.videoHeight };
    return { w: 1920, h: 1080 };
  }

  private videoAspect(): { w: number; h: number } {
    if (this.video.videoWidth && this.video.videoHeight) return { w: this.video.videoWidth, h: this.video.videoHeight };
    return this.nativeSize();
  }

  layout(): void {
    if (this.destroyed) return;
    const cw = this.stage.clientWidth;
    const ch = this.stage.clientHeight;
    if (!cw || !ch) return;
    const va = this.videoAspect();
    const nat = this.nativeSize();
    const original = settings().fitMode === 'original' && !this.touchUi;
    this.stage.classList.toggle('scroll', original);
    let W: number, H: number, L: number, T: number;
    if (original) {
      this.zoom = 1;
      W = nat.w;
      H = Math.round((nat.w * va.h) / va.w);
      L = Math.max(0, (cw - W) / 2);
      T = Math.max(0, (ch - H) / 2);
    } else {
      const s = Math.min(cw / va.w, ch / va.h);
      const bw = va.w * s;
      const bh = va.h * s;
      W = bw * this.zoom;
      H = bh * this.zoom;
      if (this.zoom <= 1.001) {
        this.zoom = 1;
        L = (cw - W) / 2;
        T = (ch - H) / 2;
      } else {
        L = clampPan(this.panL, W, cw);
        T = clampPan(this.panT, H, ch);
      }
    }
    this.panL = L;
    this.panT = T;
    this.rect = { L, T, W, H };
    const st = this.surface.style;
    st.left = `${L}px`;
    st.top = `${T}px`;
    st.width = `${W}px`;
    st.height = `${H}px`;
    this.el.classList.toggle('zoomed', this.zoom > 1);
    this.scheduleDraw();
  }

  /** 핀치 줌: (cx,cy) = stage 좌표의 기준점. 그 점 아래 원격 위치가 그대로 남도록 */
  zoomAt(z: number, cx: number, cy: number, prev: { L: number; T: number; W: number; H: number }, ncx = cx, ncy = cy): void {
    this.zoom = Math.min(6, Math.max(1, z));
    const u = (cx - prev.L) / prev.W;
    const v = (cy - prev.T) / prev.H;
    const ratio = this.zoom / (prev.W / this.baseWidth());
    const W = prev.W * ratio;
    const H = prev.H * ratio;
    this.panL = ncx - u * W;
    this.panT = ncy - v * H;
    this.layout();
  }

  private baseWidth(): number {
    const va = this.videoAspect();
    return va.w * Math.min(this.stage.clientWidth / va.w, this.stage.clientHeight / va.h);
  }

  panBy(dx: number, dy: number): void {
    if (this.zoom <= 1) return;
    this.panL += dx;
    this.panT += dy;
    this.layout();
  }

  resetZoom(): void {
    this.zoom = 1;
    this.layout();
  }

  /** 확대 중일 때 커서가 화면 밖으로 나가지 않게 따라가기 */
  follow(x: number, y: number): void {
    if (this.zoom <= 1) return;
    const cw = this.stage.clientWidth;
    const ch = this.stage.clientHeight;
    const m = Math.min(60, cw * 0.12);
    const px = this.rect.L + x * this.rect.W;
    const py = this.rect.T + y * this.rect.H;
    let dx = 0;
    let dy = 0;
    if (px < m) dx = m - px;
    else if (px > cw - m) dx = cw - m - px;
    if (py < m) dy = m - py;
    else if (py > ch - m) dy = ch - m - py;
    if (dx || dy) this.panBy(dx, dy);
  }

  /** 화면 좌표 → 원격 0~1 */
  toNorm(clientX: number, clientY: number): { x: number; y: number; inside: boolean } {
    const r = this.surface.getBoundingClientRect();
    const x = (clientX - r.left) / r.width;
    const y = (clientY - r.top) / r.height;
    const inside = x >= 0 && x <= 1 && y >= 0 && y <= 1;
    return { x: clamp01(x), y: clamp01(y), inside };
  }

  // ── 커서 ─────────────────────────────────────────────────

  private setCursor(shape: CursorShape): void {
    this.cursor = shape;
    if (this.cursorImg.src !== shape.url) this.cursorImg.src = shape.url;
    this.scheduleDraw();
  }

  /** 로컬 입력으로 커서 위치 예측 (지연 체감 줄이기) */
  setLocal(x: number, y: number, active = true): void {
    this.localPos = { x, y };
    this.localActive = active;
    this.lastLocal = performance.now();
    this.scheduleDraw();
  }

  scheduleDraw(): void {
    if (this.drawRaf) return;
    this.drawRaf = requestAnimationFrame(() => {
      this.drawRaf = 0;
      this.drawCursor();
    });
  }

  private drawCursor(): void {
    const now = performance.now();
    const recent = now - this.lastLocal < KEEP_LOCAL_MS;
    const local = !this.viewOnly && (this.localActive || recent);
    if (!this.localActive && recent) {
      // 로컬 예측 시간이 끝나면 원격 위치로 다시 그리기
      clearTimeout(this.localExpiry);
      this.localExpiry = window.setTimeout(() => this.scheduleDraw(), KEEP_LOCAL_MS - (now - this.lastLocal) + 5);
    }
    const pos = local ? this.localPos : this.remotePos;
    const visible = local || this.remotePos.vis;
    const img = this.cursorImg;
    if (!visible || !this.rect.W || this.session.status !== 'connected') {
      img.style.visibility = 'hidden';
      return;
    }
    const shape = this.cursor;
    const { W, H } = this.rect;
    let k = 1;
    let w = 20;
    let hh = 20;
    let hx = 3;
    let hy = 2;
    if (shape && shape.remote) {
      k = Math.min(2, Math.max(0.5, W / this.nativeSize().w));
      w = shape.w * k;
      hh = shape.h * k;
      hx = shape.hx * k;
      hy = shape.hy * k;
    }
    img.style.visibility = 'visible';
    img.style.width = `${w}px`;
    img.style.height = `${hh}px`;
    img.style.transform = `translate3d(${pos.x * W - hx}px, ${pos.y * H - hy}px, 0)`;
  }

  // ── 기타 ─────────────────────────────────────────────────

  private setupDrop(): void {
    let depth = 0;
    const show = (on: boolean) => {
      this.dropZone.hidden = !on;
    };
    const hasFiles = (e: DragEvent) => !!e.dataTransfer && Array.from(e.dataTransfer.types).includes('Files');
    this.el.addEventListener('dragenter', (e) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth++;
      show(true);
    });
    this.el.addEventListener('dragover', (e) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      if (e.dataTransfer) e.dataTransfer.dropEffect = 'copy';
    });
    this.el.addEventListener('dragleave', (e) => {
      if (!hasFiles(e)) return;
      depth = Math.max(0, depth - 1);
      if (!depth) show(false);
    });
    this.el.addEventListener('drop', (e) => {
      if (!hasFiles(e)) return;
      e.preventDefault();
      depth = 0;
      show(false);
      const files = Array.from(e.dataTransfer?.files || []);
      if (files.length) this.files.add(files);
    });
  }

  async acquireWakeLock(): Promise<void> {
    const wl = (navigator as Navigator & { wakeLock?: { request(t: 'screen'): Promise<{ release(): Promise<void>; released?: boolean }> } }).wakeLock;
    if (!wl || document.hidden || this.destroyed) return;
    if (this.wakeLock && !(this.wakeLock as { released?: boolean }).released) return;
    try {
      this.wakeLock = await wl.request('screen');
    } catch {
      /* 지원 안 함/거부 */
    }
  }

  setViewOnly(on: boolean): void {
    if (on) this.releaseAll();
    this.viewOnly = on;
    this.session.viewOnly = on;
    this.control({ t: 'viewOnly', on });
    this.applyViewOnlyClass();
    this.toolbar.update();
  }

  setFitMode(mode: 'fit' | 'original'): void {
    updateSettings({ fitMode: mode });
    this.layout();
  }

  disconnect(): void {
    location.hash = '#/';
  }

  showSettings(): void {
    openModal('설정', settingsPanel(this.hostInfo?.os || 'windows'));
  }
}

/**
 * 권한 프롬프트 없이 클립보드에 쓸 수 있을 때만 true.
 * 크롬 158 은 clipboard-write 가 'granted' 여도 사용자 동작 없이 writeText 하면 권한 프롬프트를 띄운다(시험으로 확인).
 * → 원격에서 저절로 바뀐 클립보드로 갑자기 프롬프트가 뜨지 않게, 방금 사용자 입력(예: 원격에서 Ctrl+C)이 있을 때만 쓴다.
 *   그 밖의 경우는 '여기에 복사' 버튼(사용자 클릭)으로 복사한다.
 */
function canWriteClipboardSilently(): boolean {
  const ua = (navigator as Navigator & { userActivation?: { isActive: boolean } }).userActivation;
  return ua ? ua.isActive : false;
}

function clamp01(v: number): number {
  return v < 0 ? 0 : v > 1 ? 1 : v;
}

function clampPan(p: number, size: number, view: number): number {
  if (size <= view) return (view - size) / 2;
  return Math.min(0, Math.max(view - size, p));
}

export function isTextField(t: EventTarget | null): boolean {
  if (!(t instanceof HTMLElement)) return false;
  if (t.isContentEditable) return true;
  const tag = t.tagName;
  if (tag === 'TEXTAREA' || tag === 'SELECT') return true;
  if (tag === 'INPUT') {
    const type = (t as HTMLInputElement).type;
    return !['checkbox', 'radio', 'button', 'submit', 'range', 'file', 'color'].includes(type);
  }
  return false;
}
