// 채팅 패널: 시청자 ↔ 원격 PC 앞의 사람(fromId "local", 원격 PC 배너에서 답장) + 다른 시청자.
// 접속 직후 최근 기록이 control `chat` 으로 다시 오므로 (id, ts) 로 중복을 거른다.
// 패널이 닫혀 있을 때 새 메시지가 오면 도구 막대 배지 + 알림(토스트).
import { h, svg, toast } from '../dom';
import { I } from '../icons';
import type { Viewer } from './viewer';

export interface ChatMsg {
  id: number;
  from: string;
  fromId: string;
  text: string;
  ts: number;
}

/** 접속 직후 이 시간 안에 온 메시지는 기록으로 보고 알리지 않는다 */
const HISTORY_GRACE_MS = 1500;
const MAX_KEEP = 200;
const MAX_LEN = 2000;

export class ChatPanel {
  readonly el: HTMLElement;
  shown = false;
  unread = 0;
  private msgs: ChatMsg[] = [];
  private seen = new Set<string>();
  /** 이 뷰어가 가졌던 세션 id 들 (다시 연결하면 바뀜) */
  private myIds = new Set<string>();
  private historyUntil = 0;
  private listEl: HTMLElement;
  private input: HTMLTextAreaElement;
  private sendBtn: HTMLButtonElement;

  constructor(private readonly v: Viewer) {
    this.listEl = h('div.chat-list', { role: 'log', 'aria-live': 'polite' });
    this.input = h('textarea.input.chat-input', { rows: 1, placeholder: '메시지 입력 (Enter 보내기, Shift+Enter 줄바꿈)', maxlength: MAX_LEN, 'aria-label': '채팅 메시지' }) as HTMLTextAreaElement;
    this.sendBtn = h('button.btn.sm.primary', { type: 'button', title: '보내기', 'aria-label': '보내기', onclick: () => this.send() }, svg(I.send)) as HTMLButtonElement;
    this.input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) {
        e.preventDefault();
        this.send();
      } else if (e.key === 'Escape') {
        e.preventDefault();
        e.stopPropagation();
        this.hide();
      }
    });
    this.input.addEventListener('input', () => this.autosize());
    this.el = h(
      'div.side-panel.chat',
      { hidden: true, role: 'dialog', 'aria-label': '채팅' },
      h(
        'div.fm-head',
        null,
        svg(I.chat),
        h('h3', null, '채팅'),
        h('button.icon-btn.sm', { type: 'button', title: '닫기', 'aria-label': '닫기', onclick: () => this.hide() }, svg(I.x)),
      ),
      h('div.panel-note.chat-note', null, '원격 PC 화면의 알림 막대에 표시되고, 원격 PC 앞의 사람이 답장할 수 있습니다. 이 PC 를 보는 다른 시청자에게도 보입니다.'),
      this.listEl,
      h('div.chat-compose', null, this.input, this.sendBtn),
    );
    this.el.addEventListener('pointerdown', (e) => e.stopPropagation());
    this.render();
  }

  /** control 이 다시 열림 (재접속 포함): 곧 오는 메시지는 기록 */
  onReady(): void {
    this.historyUntil = performance.now() + HISTORY_GRACE_MS;
    if (this.v.selfId) this.myIds.add(this.v.selfId);
  }

  setSelf(id: string): void {
    if (id) this.myIds.add(id);
  }

  toggle(): void {
    if (this.shown) this.hide();
    else this.show();
  }

  show(): void {
    this.shown = true;
    this.el.hidden = false;
    this.unread = 0;
    this.v.toolbar.update();
    this.render();
    setTimeout(() => this.input.focus(), 0);
  }

  hide(): void {
    this.shown = false;
    this.el.hidden = true;
    this.v.toolbar.update();
    this.v.focusStage();
  }

  onMessage(m: ChatMsg): void {
    const key = `${m.id}:${m.ts}`;
    if (this.seen.has(key)) return;
    this.seen.add(key);
    this.msgs.push(m);
    this.msgs.sort((a, b) => a.ts - b.ts || a.id - b.id);
    if (this.msgs.length > MAX_KEEP) this.msgs.splice(0, this.msgs.length - MAX_KEEP);
    const mine = this.myIds.has(m.fromId) || m.fromId === this.v.selfId;
    const fresh = performance.now() > this.historyUntil;
    if (!mine && fresh && !this.shown) {
      this.unread++;
      const who = m.fromId === 'local' ? m.from || '원격 PC' : m.from || '시청자';
      toast(`${who}: ${m.text.length > 80 ? `${m.text.slice(0, 80)}…` : m.text}`, { level: 'info', ms: 6000, action: { label: '열기', run: () => this.show() } });
      this.v.toolbar.update();
    }
    this.render();
  }

  private send(): void {
    const text = this.input.value.trim();
    if (!text) return;
    if (!this.v.control({ t: 'chat', text: text.slice(0, MAX_LEN) })) {
      toast('연결되지 않아 보내지 못했습니다', { level: 'warn' });
      return;
    }
    this.input.value = '';
    this.autosize();
    this.input.focus();
  }

  private autosize(): void {
    this.input.style.height = 'auto';
    this.input.style.height = `${Math.min(120, this.input.scrollHeight + 2)}px`;
  }

  private render(): void {
    if (!this.shown) return;
    const atBottom = this.listEl.scrollHeight - this.listEl.scrollTop - this.listEl.clientHeight < 40;
    if (!this.msgs.length) {
      this.listEl.replaceChildren(h('div.chat-empty', null, '아직 메시지가 없습니다.'));
      return;
    }
    let lastDay = '';
    const items: HTMLElement[] = [];
    for (const m of this.msgs) {
      const d = new Date(m.ts);
      const day = d.toLocaleDateString('ko-KR', { month: 'long', day: 'numeric', weekday: 'short' });
      if (day !== lastDay) {
        lastDay = day;
        items.push(h('div.chat-day', null, day));
      }
      const mine = this.myIds.has(m.fromId) || m.fromId === this.v.selfId;
      const local = m.fromId === 'local';
      const time = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
      items.push(
        h(
          `div.chat-msg${mine ? '.me' : ''}${local ? '.local' : ''}`,
          null,
          !mine && h('div.chat-from', null, local && svg(I.monitor), m.from || (local ? '원격 PC' : '시청자')),
          h('div.chat-bubble', null, m.text),
          h('div.chat-time', null, time),
        ),
      );
    }
    this.listEl.replaceChildren(...items);
    if (atBottom || this.listEl.scrollTop === 0) this.listEl.scrollTop = this.listEl.scrollHeight;
  }
}
