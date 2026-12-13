// 접속 기록 (TailDesk 서버 /api/history) — 누가 언제 어느 PC 에 붙었나.
import { clear, clockText, h, svg } from './dom';
import { APP_LABEL } from './env';
import { I } from './icons';
import { serverHistory, serverLabel, type HistoryEntry } from './server';

function durationText(ms: number): string {
  const s = Math.max(0, Math.round(ms / 1000));
  if (s < 60) return `${s}초`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}분`;
  const hh = Math.floor(m / 60);
  return m % 60 ? `${hh}시간 ${m % 60}분` : `${hh}시간`;
}

function dayText(ms: number): string {
  const d = new Date(ms);
  const today = new Date();
  const y = new Date(today.getFullYear(), today.getMonth(), today.getDate() - 1);
  const same = (a: Date, b: Date) => a.getFullYear() === b.getFullYear() && a.getMonth() === b.getMonth() && a.getDate() === b.getDate();
  if (same(d, today)) return '오늘';
  if (same(d, y)) return '어제';
  const wd = '일월화수목금토'[d.getDay()];
  return `${d.getFullYear() !== today.getFullYear() ? `${d.getFullYear()}년 ` : ''}${d.getMonth() + 1}월 ${d.getDate()}일 (${wd})`;
}

function row(e: HistoryEntry): HTMLElement {
  const who = [e.fromDevice || e.addr || '알 수 없는 기기', e.fromUser && e.fromUser !== e.fromDevice && e.fromUser !== 'local' ? e.fromUser : ''].filter(Boolean).join(' · ');
  const app = e.kind === 'ai' ? 'AI (CLI/API)' : APP_LABEL[e.client?.app] || e.client?.app || '웹';
  const clientName = e.client?.name && e.kind !== 'ai' && e.client.name !== APP_LABEL[e.client.app] ? e.client.name : '';
  const time = e.active ? `${clockText(e.start)}부터 · 진행 중 ${durationText(Date.now() - e.start)}` : e.end ? `${clockText(e.start)} · ${durationText(e.end - e.start)}` : `${clockText(e.start)} · 끝 모름`;
  const icon = e.kind === 'ai' ? I.bot : e.client?.platform === 'android' || e.client?.platform === 'ios' ? I.phone : I.monitor;
  return h(
    `div.hist-row${e.active ? '.live' : ''}`,
    null,
    h('div.sess-ic', null, svg(icon)),
    h(
      'div.hist-text',
      null,
      h(
        'div.hist-who',
        null,
        h('span', null, who),
        h('span.hist-arrow', null, '→'),
        h('span.hist-dev', null, e.device || e.deviceId),
        e.active && h('span.badge.live', null, '진행 중'),
        e.kind === 'ai' && h('span.badge.ai', null, 'AI'),
        e.relayed && h('span.badge', { title: 'TailDesk 서버를 거쳐 시그널링했습니다' }, '서버 경유'),
        e.viewOnly && h('span.badge', null, '보기 전용'),
      ),
      h('div.hist-sub', { title: `세션 ${e.sessionId} · ${e.addr}` }, [time, app, clientName].filter(Boolean).join(' · ')),
    ),
  );
}

/** 접속 기록 창 본문 */
export function historyPanel(): HTMLElement {
  let device = '';
  let devices: [string, string][] = [];
  const sel = h('select.select') as HTMLSelectElement;
  const info = h('div.hist-info');
  const list = h('div.hist-list');
  const refresh = h('button.btn.sm.ghost', { type: 'button', onclick: () => void load() }, svg(I.refresh), h('span', null, '새로 고침'));
  sel.addEventListener('change', () => {
    device = sel.value;
    void load();
  });

  async function load(): Promise<void> {
    refresh.setAttribute('disabled', '');
    info.textContent = '불러오는 중…';
    try {
      const { server, history } = await serverHistory(500, device || undefined);
      // 기기 고르기 (전체 목록을 볼 때 모아 둔다)
      if (!device) {
        const m = new Map<string, string>();
        for (const e of history.entries) if (!m.has(e.deviceId)) m.set(e.deviceId, e.device || e.deviceId);
        devices = [...m.entries()].sort((a, b) => a[1].localeCompare(b[1], 'ko'));
      }
      clear(sel);
      sel.appendChild(h('option', { value: '' }, '모든 PC'));
      for (const [id, name] of devices) sel.appendChild(h('option', { value: id }, name === id ? id : `${name} (${id})`));
      sel.value = device;
      info.textContent = `${serverLabel(server)} · ${history.entries.length}건${history.total > history.entries.length && !device ? ` (전체 ${history.total}건 중 최근)` : ''}`;
      clear(list);
      if (!history.entries.length) {
        list.appendChild(h('div.hist-empty', null, '아직 접속 기록이 없습니다.'));
        return;
      }
      let day = '';
      for (const e of history.entries) {
        const d = dayText(e.start);
        if (d !== day) {
          day = d;
          list.appendChild(h('div.hist-day', null, d));
        }
        list.appendChild(row(e));
      }
    } catch (err) {
      info.textContent = '';
      clear(list);
      list.appendChild(
        h(
          'div.hist-empty',
          null,
          svg(I.wifiOff),
          h('div', null, `접속 기록을 가져오지 못했습니다: ${(err as Error).message}`),
          h('div.muted.small', null, '접속 기록은 TailDesk 서버(han-ubuntu)가 모읍니다. 설정에서 서버 주소를 확인해 주세요.'),
        ),
      );
    } finally {
      refresh.removeAttribute('disabled');
    }
  }

  void load();
  return h('div.history', null, h('div.hist-bar', null, sel, info, refresh), list);
}
