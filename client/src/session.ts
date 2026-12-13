// 연결 계층 (docs/PROTOCOL.md 1~2장).
// WebSocket 시그널링 → RTCPeerConnection(에이전트가 offer) → 데이터채널 input/control/file(+fs) + H.264 영상 (+ Opus 소리).
// 끊기면 3초 뒤 재접속 (kicked 를 받았으면 재접속하지 않음). control 의 ping/pong 으로 RTT 측정.
// TailDesk 서버(6장): 자동이면 직접 먼저, 3초 안에 원격 PC 가 답하지 않으면 서버 경유 시그널링(ws://서버/ws/{기기}).
// ICE 서버는 서버의 /api/ice (TURN). 'TURN 강제' 설정이면 iceTransportPolicy=relay.
import { clientInfo } from './env';
import { wsUrl } from './hosts';
import { cachedIceServers, iceServers, linkMode, relayUrl, type LinkMode } from './server';
import {
  PROTOCOL_VERSION,
  type AgentControl,
  type AgentSignal,
  type ClientControl,
  type ClientSignal,
  type HostInfo,
  type IceCandidateJson,
  type InputEvent,
  type SessionInfo,
} from './proto';

export type Status =
  /** 처음 연결 중 */
  | 'connecting'
  /** 끊겨서 다시 연결 기다리는/시도 중 */
  | 'reconnecting'
  /** 영상·채널 연결됨 */
  | 'connected'
  /** 다른 사용자/원격 PC 가 끊음 — 재접속 안 함 */
  | 'kicked'
  /** 사용자가 닫음 */
  | 'closed';

export interface SessionHandlers {
  status?(s: Status, detail: string): void;
  welcome?(w: { sessionId: string; host: HostInfo; you: SessionInfo }): void;
  control?(m: AgentControl): void;
  /** 영상 트랙 (영상만 든 스트림) */
  stream?(s: MediaStream): void;
  /** (media) 소리 트랙 (소리만 든 스트림). 에이전트에 audio on 을 보내야 패킷이 흐른다 */
  audio?(s: MediaStream): void;
  /** input/control 채널이 열림 (재연결 포함) */
  ready?(): void;
  rtt?(ms: number): void;
  error?(msg: string): void;
  /** 연결을 정리하기 직전 (마지막 화면을 붙잡아 두는 용도) */
  closing?(): void;
  /** fs 채널 메시지 (텍스트 = JSON, 바이너리 = id 머리 + 데이터) */
  fs?(data: string | ArrayBuffer): void;
  /** fs 채널 열림/닫힘 */
  fsState?(open: boolean): void;
}

const RECONNECT_MS = 3000;
const PING_MS = 2000;
/** 직접 접속이 이만큼 안 되면 서버 경유로 */
const FALLBACK_MS = 3000;

export class RemoteSession {
  status: Status = 'connecting';
  sessionId = '';
  host: HostInfo | null = null;
  you: SessionInfo | null = null;
  pc: RTCPeerConnection | null = null;
  input: RTCDataChannel | null = null;
  control: RTCDataChannel | null = null;
  file: RTCDataChannel | null = null;
  /** 원격 파일 관리자 채널 (구 에이전트는 없음) */
  fs: RTCDataChannel | null = null;
  /** 재접속 시도 횟수 (연결 성공 시 0) */
  attempts = 0;
  lastRtt = 0;
  kickedReason = '';
  everConnected = false;
  /** (media) 마지막 offer 에 소리(m=audio)가 있었나 — 구버전 에이전트는 없음 */
  offerHasAudio = false;
  /** 지금 시그널링 경로: 원격 PC 직접 / TailDesk 서버 경유 */
  route: 'direct' | 'server' = 'direct';

  private ws: WebSocket | null = null;
  private gen = 0;
  private stopped = false;
  private kicked = false;
  private pendingIce: IceCandidateJson[] = [];
  private reconnectTimer = 0;
  private pingTimer = 0;
  private disconnectTimer = 0;
  private lastError = '';
  private mode: LinkMode = 'auto';
  private welcomed = false;
  private triedServer = false;
  private directError = '';
  private fallbackTimer = 0;
  private ice: RTCIceServer[] = [];

  constructor(
    readonly key: string,
    public viewOnly: boolean,
    private h: SessionHandlers,
  ) {}

  start(): void {
    this.stopped = false;
    this.kicked = false;
    this.kickedReason = '';
    this.attempts = 0;
    this.connect();
  }

  /** 사용자가 끊음 (bye 후 닫기) */
  stop(): void {
    this.stopped = true;
    clearTimeout(this.reconnectTimer);
    this.sendSignal({ t: 'bye' });
    this.teardown();
    this.setStatus('closed', '');
  }

  /** 대기 없이 바로 다시 연결 */
  reconnectNow(): void {
    clearTimeout(this.reconnectTimer);
    this.stopped = false;
    this.kicked = false;
    this.kickedReason = '';
    this.connect();
  }

  sendInput(ev: InputEvent): boolean {
    const dc = this.input;
    if (!dc || dc.readyState !== 'open') return false;
    dc.send(JSON.stringify(ev));
    return true;
  }

  sendControl(m: ClientControl): boolean {
    const dc = this.control;
    if (!dc || dc.readyState !== 'open') return false;
    dc.send(JSON.stringify(m));
    return true;
  }

  get channelsOpen(): boolean {
    return this.input?.readyState === 'open' && this.control?.readyState === 'open';
  }

  // ── 내부 ──

  private setStatus(s: Status, detail: string): void {
    this.status = s;
    this.h.status?.(s, detail);
  }

  private connect(): void {
    this.teardown();
    const gen = ++this.gen;
    this.lastError = '';
    this.welcomed = false;
    this.triedServer = false;
    this.directError = '';
    this.mode = linkMode();
    this.ice = this.mode === 'direct' ? [] : cachedIceServers();
    this.setStatus(this.everConnected || this.attempts > 0 ? 'reconnecting' : 'connecting', '연결하는 중…');
    if (this.mode === 'server' || this.mode === 'turn') {
      void this.viaServer(gen, false);
      return;
    }
    this.openWs(gen, wsUrl(this.key), 'direct');
    if (this.mode === 'auto') {
      // TURN 자격을 미리 받아 두고, 원격 PC 가 3초 안에 답하지 않으면 서버를 거쳐 다시 시도
      void iceServers().then((list) => {
        if (gen === this.gen && !this.pc) this.ice = list;
      });
      this.fallbackTimer = window.setTimeout(() => {
        if (gen === this.gen && !this.welcomed) void this.viaServer(gen, true);
      }, FALLBACK_MS);
    }
  }

  /** TailDesk 서버 경유 시그널링. fallback = 직접 접속이 안 돼서 넘어옴 */
  private async viaServer(gen: number, fallback: boolean): Promise<void> {
    clearTimeout(this.fallbackTimer);
    if (this.triedServer) return;
    this.triedServer = true;
    this.setStatus(this.status, fallback ? '직접 연결이 안 돼 TailDesk 서버를 거쳐 연결하는 중…' : 'TailDesk 서버를 거쳐 연결하는 중…');
    const [url, ice] = await Promise.all([relayUrl(this.key), iceServers()]);
    if (gen !== this.gen) return;
    if (!url) {
      // 서버가 없으면 직접 시도를 계속 기다린다 (이미 끊겼으면 재접속 대기)
      if (fallback && this.ws) return;
      this.lost(fallback ? `${this.directError || '에이전트에 연결할 수 없습니다'} (TailDesk 서버도 연결 안 됨)` : 'TailDesk 서버에 연결할 수 없습니다');
      return;
    }
    if (this.mode === 'turn' && !ice.length) {
      this.lost('TURN 자격을 받지 못했습니다 (서버에 TURN 이 없음)');
      return;
    }
    this.ice = ice;
    this.openWs(gen, url, 'server');
  }

  private openWs(gen: number, url: string, route: 'direct' | 'server'): void {
    // 앞선 시도(직접)는 버린다
    this.dropWs();
    this.route = route;
    let ws: WebSocket;
    try {
      ws = new WebSocket(url);
    } catch (e) {
      if (route === 'direct' && this.mode === 'auto') void this.viaServer(gen, true);
      else this.scheduleReconnect(`주소가 올바르지 않습니다: ${(e as Error).message}`);
      return;
    }
    this.ws = ws;
    ws.onopen = () => {
      if (gen !== this.gen) return;
      this.sendSignal({ t: 'hello', client: clientInfo(), viewOnly: this.viewOnly, version: PROTOCOL_VERSION });
      this.setStatus(this.status, '원격 PC 와 협상하는 중…');
    };
    ws.onmessage = (ev) => {
      if (gen !== this.gen || typeof ev.data !== 'string') return;
      let msg: AgentSignal;
      try {
        msg = JSON.parse(ev.data) as AgentSignal;
      } catch {
        return;
      }
      void this.onSignal(msg, gen);
    };
    ws.onclose = (ev) => {
      if (gen !== this.gen || this.ws !== ws) return;
      const why =
        this.lastError || (ev.code === 1006 ? (route === 'server' ? 'TailDesk 서버를 거쳐서도 연결할 수 없습니다' : '에이전트에 연결할 수 없습니다') : '연결이 끊겼습니다');
      // 직접 접속이 협상 전에 끊김(에이전트가 거절한 게 아니면) → 바로 서버 경유
      if (route === 'direct' && !this.welcomed && !this.lastError && this.mode === 'auto' && !this.triedServer) {
        this.ws = null;
        this.directError = why;
        void this.viaServer(gen, true);
        return;
      }
      this.lost(why);
    };
    ws.onerror = () => {
      /* onclose 가 이어서 온다 */
    };
  }

  private async onSignal(msg: AgentSignal, gen: number): Promise<void> {
    switch (msg.t) {
      case 'welcome':
        this.welcomed = true;
        clearTimeout(this.fallbackTimer);
        this.sessionId = msg.sessionId;
        this.host = msg.host;
        this.you = msg.you;
        this.h.welcome?.(msg);
        this.ensurePc(gen);
        break;
      case 'offer': {
        const pc = this.ensurePc(gen);
        this.offerHasAudio = /^m=audio /m.test(msg.sdp);
        try {
          await pc.setRemoteDescription({ type: 'offer', sdp: msg.sdp });
          if (gen !== this.gen) return;
          for (const c of this.pendingIce.splice(0)) await pc.addIceCandidate(c).catch(() => {});
          const answer = await pc.createAnswer();
          if (gen !== this.gen) return;
          // (참고) 최신 크롬의 DTLS 키 교환 그룹 문제는 에이전트 쪽 webrtc-dtls 패치로 해결 — SDP 수정 불필요
          await pc.setLocalDescription(answer);
          this.sendSignal({ t: 'answer', sdp: pc.localDescription?.sdp || answer.sdp || '' });
        } catch (e) {
          this.h.error?.(`영상 협상 실패: ${(e as Error).message}`);
          this.lastError = '영상 협상에 실패했습니다';
          this.ws?.close();
        }
        break;
      }
      case 'ice': {
        const pc = this.pc;
        if (!msg.candidate?.candidate) break;
        if (pc && pc.remoteDescription) await pc.addIceCandidate(msg.candidate).catch(() => {});
        else this.pendingIce.push(msg.candidate);
        break;
      }
      case 'kicked':
        this.kicked = true;
        this.kickedReason = msg.reason || '연결이 끊겼습니다';
        clearTimeout(this.reconnectTimer);
        this.h.closing?.();
        this.teardown();
        this.setStatus('kicked', this.kickedReason);
        break;
      case 'error':
        this.lastError = msg.message;
        this.h.error?.(msg.message);
        break;
    }
  }

  private ensurePc(gen: number): RTCPeerConnection {
    if (this.pc) return this.pc;
    const pc = new RTCPeerConnection({ iceServers: this.ice, iceTransportPolicy: this.mode === 'turn' ? 'relay' : 'all' });
    this.pc = pc;
    pc.onicecandidate = (e) => {
      if (gen !== this.gen) return;
      const c = e.candidate;
      if (!c || !c.candidate) return; // 후보 끝
      this.sendSignal({ t: 'ice', candidate: c.toJSON() as IceCandidateJson });
    };
    pc.ontrack = (e) => {
      if (gen !== this.gen) return;
      // 영상·소리를 각자 스트림으로 (같은 스트림이면 소리 트랙이 video 요소에 섞임)
      if (e.track.kind === 'audio') {
        this.h.audio?.(new MediaStream([e.track]));
        return;
      }
      // 지연 최소화: 지터 버퍼 목표 0
      const r = e.receiver as RTCRtpReceiver & { playoutDelayHint?: number; jitterBufferTarget?: number | null };
      try {
        if ('jitterBufferTarget' in r) r.jitterBufferTarget = 0;
        if ('playoutDelayHint' in r) r.playoutDelayHint = 0;
      } catch {
        /* 지원 안 함 */
      }
      this.h.stream?.(new MediaStream([e.track]));
    };
    pc.ondatachannel = (e) => {
      if (gen !== this.gen) return;
      const dc = e.channel;
      dc.binaryType = 'arraybuffer';
      if (dc.label === 'input') this.input = dc;
      else if (dc.label === 'control') {
        this.control = dc;
        dc.onmessage = (m) => {
          if (gen !== this.gen || typeof m.data !== 'string') return;
          let msg: AgentControl;
          try {
            msg = JSON.parse(m.data) as AgentControl;
          } catch {
            return;
          }
          if (msg.t === 'pong') {
            this.lastRtt = Math.max(0, performance.now() - msg.ts);
            this.h.rtt?.(this.lastRtt);
          }
          this.h.control?.(msg);
        };
      } else if (dc.label === 'file') this.file = dc;
      else if (dc.label === 'fs') {
        this.fs = dc;
        dc.onmessage = (m) => {
          if (gen === this.gen) this.h.fs?.(m.data as string | ArrayBuffer);
        };
        dc.addEventListener('open', () => {
          if (gen === this.gen) this.h.fsState?.(true);
        });
        dc.addEventListener('close', () => {
          if (gen === this.gen) this.h.fsState?.(false);
        });
        if (dc.readyState === 'open') this.h.fsState?.(true);
        return;
      }
      dc.onopen = () => this.checkReady(gen);
      if (dc.readyState === 'open') this.checkReady(gen);
    };
    pc.onconnectionstatechange = () => {
      if (gen !== this.gen) return;
      const st = pc.connectionState;
      if (st === 'connected') {
        clearTimeout(this.disconnectTimer);
        this.attempts = 0;
        this.everConnected = true;
        this.setStatus('connected', '');
      } else if (st === 'failed') {
        this.lastError = '영상 연결(WebRTC)이 실패했습니다';
        this.ws?.close();
        this.lost(this.lastError);
      } else if (st === 'disconnected') {
        // 잠깐 끊김은 ICE 가 스스로 복구할 수 있음 → 6초 기다려 보고 다시 연결
        clearTimeout(this.disconnectTimer);
        this.disconnectTimer = window.setTimeout(() => {
          if (gen === this.gen && pc.connectionState === 'disconnected') {
            this.lastError = '영상 연결이 끊겼습니다';
            this.ws?.close();
            this.lost(this.lastError);
          }
        }, 6000);
        this.setStatus('reconnecting', '네트워크가 불안정합니다…');
      }
    };
    return pc;
  }

  private checkReady(gen: number): void {
    if (gen !== this.gen || !this.channelsOpen) return;
    clearInterval(this.pingTimer);
    const ping = () => this.sendControl({ t: 'ping', ts: performance.now() });
    ping();
    this.pingTimer = window.setInterval(ping, PING_MS);
    this.h.ready?.();
  }

  private lost(why: string): void {
    if (this.pc) this.h.closing?.();
    this.teardown();
    if (this.stopped || this.kicked) return;
    this.scheduleReconnect(why);
  }

  private scheduleReconnect(why: string): void {
    clearTimeout(this.reconnectTimer);
    this.attempts++;
    this.setStatus('reconnecting', why);
    this.reconnectTimer = window.setTimeout(() => {
      if (!this.stopped && !this.kicked) this.connect();
    }, RECONNECT_MS);
  }

  private sendSignal(m: ClientSignal): void {
    const ws = this.ws;
    if (ws && ws.readyState === WebSocket.OPEN) ws.send(JSON.stringify(m));
  }

  /** 시그널링 소켓만 닫기 (이벤트는 버림) */
  private dropWs(): void {
    if (!this.ws) return;
    const ws = this.ws;
    this.ws = null;
    ws.onopen = ws.onmessage = ws.onclose = ws.onerror = null;
    try {
      ws.close();
    } catch {
      /* 무시 */
    }
  }

  private teardown(): void {
    this.gen++;
    clearTimeout(this.fallbackTimer);
    clearInterval(this.pingTimer);
    clearTimeout(this.disconnectTimer);
    this.pendingIce = [];
    const hadFs = !!this.fs;
    for (const dc of [this.input, this.control, this.file, this.fs]) {
      try {
        dc?.close();
      } catch {
        /* 무시 */
      }
    }
    this.input = this.control = this.file = this.fs = null;
    if (hadFs) this.h.fsState?.(false);
    if (this.pc) {
      try {
        this.pc.close();
      } catch {
        /* 무시 */
      }
      this.pc = null;
    }
    this.dropWs();
  }
}
