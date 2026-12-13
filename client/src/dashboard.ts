// 대시보드: 테일넷 기기 목록 + 각 PC 에 붙은 세션 + 끊기 + 연결.
import { clear, clockText, h, sinceText, svg, toast } from './dom';
import { APP_LABEL, clientInfo } from './env';
import { historyPanel } from './history';
import { addSavedHost, api, discover, normHost, removeSavedHost, type Discovery, type HostEntry } from './hosts';
import { I, OS_LABEL, osIcon } from './icons';
import type { DesktopState, SessionInfo } from './proto';
import { serverStatusLine } from './server';
import { settingsPanel } from './settings';

const REFRESH_MS = 5000;

export function viewHref(key: string, viewOnly = false): string {
  return `#/view/${key}${viewOnly ? '?viewOnly=1' : ''}`;
}

export function desktopStateText(st: DesktopState | undefined): { text: string; icon: string; warn: boolean } {
  if (!st) return { text: '상태 모름', icon: I.monitor, warn: false };
  if (st.problems && st.problems.length) return { text: st.problems.join(' / '), icon: I.alert, warn: true };
  if (st.desktop === 'winlogon' || st.desktop === 'login')
    return { text: st.user ? `${st.user} · 로그인/잠금 화면` : '로그인 화면', icon: I.lock, warn: true };
  if (st.locked) return { text: st.user ? `${st.user} · 잠김` : '잠김', icon: I.lock, warn: true };
  if (st.desktop === 'screensaver') return { text: st.user ? `${st.user} · 화면 보호기` : '화면 보호기', icon: I.monitor, warn: false };
  if (st.user) return { text: `${st.user} 사용 중`, icon: I.user, warn: false };
  return { text: '로그인한 사용자 없음', icon: I.user, warn: false };
}

export function sessionLabel(s: SessionInfo): { title: string; sub: string } {
  const who = [s.device || s.addr || '알 수 없는 기기', s.user && s.user !== s.device ? s.user : '']
    .filter(Boolean)
    .join(' · ');
  const app = s.kind === 'ai' ? 'AI (CLI/API)' : APP_LABEL[s.client?.app] || s.client?.app || '웹';
  const extra = [app, s.client?.name && s.kind !== 'ai' && s.client.name !== APP_LABEL[s.client.app] ? s.client.name : '', s.viewOnly ? '보기 전용' : '']
    .filter(Boolean)
    .join(' · ');
  return { title: who, sub: extra };
}

/** 2번 눌러야 실행되는 위험 버튼 (끊기) */
export function confirmButton(label: string, confirmLabel: string, run: () => Promise<void> | void, cls = 'btn.sm.danger-ghost'): HTMLButtonElement {
  let armed = false;
  let timer = 0;
  const btn = h(`button.${cls}`, { type: 'button' }, label) as HTMLButtonElement;
  btn.addEventListener('click', async (e) => {
    e.stopPropagation();
    if (!armed) {
      armed = true;
      btn.textContent = confirmLabel;
      btn.classList.add('armed');
      timer = window.setTimeout(() => {
        armed = false;
        btn.textContent = label;
        btn.classList.remove('armed');
      }, 3000);
      return;
    }
    clearTimeout(timer);
    btn.disabled = true;
    btn.textContent = '끊는 중…';
    try {
      await run();
    } finally {
      btn.disabled = false;
      armed = false;
      btn.textContent = label;
      btn.classList.remove('armed');
    }
  });
  return btn;
}

export function openModal(title: string, body: HTMLElement): () => void {
  const close = () => {
    wrap.remove();
    document.removeEventListener('keydown', onKey, true);
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      close();
    }
  };
  const wrap = h(
    'div.modal-wrap',
    { onclick: (e: Event) => e.target === wrap && close() },
    h('div.modal', { role: 'dialog', 'aria-label': title }, h('div.modal-head', null, h('h2', null, title), h('button.icon-btn', { 'aria-label': '닫기', onclick: close }, svg(I.x))), h('div.modal-body', null, body)),
  );
  document.body.appendChild(wrap);
  document.addEventListener('keydown', onKey, true);
  return close;
}

interface CardSlot {
  el: HTMLElement;
  sig: string;
}

export function mountDashboard(root: HTMLElement): () => void {
  let disposed = false;
  let timer = 0;
  let busy = false;
  let last: Discovery | null = null;
  let lastAt = 0;
  let firstLoad = true;
  const cards = new Map<string, CardSlot>();

  const refreshBtn = h('button.icon-btn', { title: '새로 고침', 'aria-label': '새로 고침', onclick: () => refresh(true) }, svg(I.refresh));
  const settingsBtn = h('button.icon-btn', { title: '설정', 'aria-label': '설정', onclick: () => openModal('설정', settingsPanel()) }, svg(I.settings));
  const historyBtn = h('button.icon-btn', { title: '접속 기록', 'aria-label': '접속 기록', onclick: () => openModal('접속 기록', historyPanel()) }, svg(I.activity));

  const input = h('input.input', {
    type: 'text',
    placeholder: '호스트 주소 추가 — 예: hp-windows, 100.101.102.103, 127.0.0.1:47810',
    autocomplete: 'off',
    autocapitalize: 'off',
    spellcheck: 'false',
    inputmode: 'url',
    enterkeyhint: 'done',
  }) as HTMLInputElement;
  const addForm = h(
    'form.add-host',
    {
      onsubmit: (e: Event) => {
        e.preventDefault();
        const key = normHost(input.value);
        if (!key) {
          toast('주소 형식이 올바르지 않습니다. 기기 이름이나 100.x.y.z 형태의 테일넷 IP 를 넣어 주세요.', { level: 'warn' });
          return;
        }
        addSavedHost(key);
        input.value = '';
        toast(`${key} 를 추가했습니다`, { level: 'ok' });
        refresh(true);
      },
    },
    input,
    h('button.btn.primary', { type: 'submit' }, svg(I.plus), h('span', null, '추가')),
  );

  const sourceLine = h('div.dash-source');
  const serverLine = h('div.dash-server');
  const grid = h('div.grid');
  const others = h('div.grid.compact');
  const othersBox = h('details.others', null, h('summary', null, ''), others);
  const empty = h('div.empty');

  const page = h(
    'div.dash',
    null,
    h(
      'header.dash-head',
      null,
      h('div.brand', null, svg(I.logo, 'logo'), h('div', null, h('h1', null, 'TailDesk'), h('div.brand-sub', null, `테일넷 원격 데스크톱 · 이 기기: ${clientInfo().name}`))),
      h('div.head-actions', null, historyBtn, refreshBtn, settingsBtn),
    ),
    addForm,
    sourceLine,
    serverLine,
    empty,
    grid,
    othersBox,
  );
  clear(root);
  root.appendChild(page);

  function hostCard(e: HostEntry): HTMLElement {
    const st = e.info?.state;
    const sessions = e.info?.sessions || [];
    const head = h(
      'div.card-head',
      null,
      h(`div.os-ic.${e.os}`, { title: OS_LABEL[e.os] || '' }, svg(osIcon(e.os))),
      h(
        'div.titles',
        null,
        h(
          'div.name',
          null,
          e.name,
          e.thisDevice && h('span.badge.self', null, '이 기기'),
          e.registered && h('span.badge.srv', { title: 'TailDesk 서버에 연결됨 — 직접 연결이 안 되면 서버를 거쳐 접속합니다' }, '서버'),
        ),
        h('div.sub', null, [e.info?.hostname && e.info.hostname.toLowerCase() !== e.name.toLowerCase() ? e.info.hostname : '', e.detail].filter(Boolean).join(' · ')),
      ),
      e.info
        ? h('span.pill.ok', null, '온라인')
        : e.reach === 'unreachable'
          ? h('span.pill.bad', { title: e.error || '' }, '응답 없음')
          : h('span.pill.muted', null, '확인 중'),
      (e.saved || e.seed) &&
        e.saved &&
        h(
          'button.icon-btn.sm',
          {
            title: '목록에서 삭제',
            'aria-label': '목록에서 삭제',
            onclick: () => {
              removeSavedHost(e.key);
              toast(`${e.key} 를 목록에서 뺐습니다`);
              refresh(true);
            },
          },
          svg(I.trash),
        ),
    );

    if (!e.info) {
      return h(
        'article.card.unreach',
        null,
        head,
        h(
          'div.card-msg',
          null,
          svg(I.wifiOff),
          h(
            'div',
            null,
            h('div', null, e.reach === 'unreachable' ? 'TailDesk 에이전트가 응답하지 않습니다.' : '확인하는 중…'),
            e.reach === 'unreachable' && h('div.muted.small', null, `${e.error || ''} — PC 가 꺼져 있거나, 에이전트가 설치·실행되지 않았거나, 주소가 틀렸을 수 있습니다.`),
          ),
        ),
        h('div.card-actions', null, h('a.btn.ghost', { href: viewHref(e.key) }, svg(I.play), h('span', null, '그래도 연결'))),
      );
    }

    const ds = desktopStateText(st);
    const stateRow = h(
      'div.card-state',
      null,
      h(`span.state${ds.warn ? '.warn' : ''}`, null, svg(ds.icon), ds.text),
      st && !st.capturing && sessions.some((s) => s.kind === 'viewer') && h('span.state.warn', null, svg(I.alert), '화면 캡처 안 됨'),
      e.info.displays.length > 1 && h('span.state', null, svg(I.display), `모니터 ${e.info.displays.length}개`),
    );

    const sessBox = h(
      'div.sessions',
      null,
      h('div.sess-title', null, sessions.length ? `연결된 세션 ${sessions.length}` : '연결된 세션 없음'),
      ...sessions.map((s) => {
        const l = sessionLabel(s);
        return h(
          `div.sess${s.kind === 'ai' ? '.ai' : ''}`,
          null,
          h('div.sess-ic', null, svg(s.kind === 'ai' ? I.bot : s.client?.platform === 'android' || s.client?.platform === 'ios' ? I.phone : I.monitor)),
          h(
            'div.sess-text',
            null,
            h('div.sess-who', null, l.title, s.kind === 'ai' && h('span.badge.ai', null, 'AI'), s.viewOnly && h('span.badge', null, '보기 전용')),
            h('div.sess-sub', { title: `시작: ${clockText(s.since)} · 마지막 활동: ${clockText(s.lastActive)} · ${s.addr}` }, [l.sub, sinceText(s.since)].filter(Boolean).join(' · ')),
          ),
          confirmButton('끊기', '정말 끊기', async () => {
            try {
              await api.kick(e.key, s.id);
              toast(`${l.title} 세션을 끊었습니다${s.kind === 'ai' ? ' (그 주소의 AI 호출은 10분간 차단)' : ''}`, { level: 'ok' });
            } catch (err) {
              toast(`끊지 못했습니다: ${(err as Error).message}`, { level: 'error' });
            }
            // 에이전트가 세션을 정리할 시간을 조금 준 뒤 갱신
            setTimeout(() => void refresh(true), 400);
          }),
        );
      }),
    );

    return h(
      'article.card',
      null,
      head,
      stateRow,
      sessBox,
      h(
        'div.card-actions',
        null,
        h('a.btn.primary', { href: viewHref(e.key) }, svg(I.play), h('span', null, '연결')),
        h('a.btn.ghost', { href: viewHref(e.key, true) }, svg(I.eye), h('span', null, '보기 전용으로 연결')),
      ),
    );
  }

  function compactCard(e: HostEntry): HTMLElement {
    return h(
      `div.mini${e.online ? '' : '.off'}`,
      { title: e.detail },
      h(`div.os-ic.sm.${e.os}`, null, svg(osIcon(e.os))),
      h('div.mini-text', null, h('div.name', null, e.name, e.thisDevice && h('span.badge.self', null, '이 기기')), h('div.sub', null, `${OS_LABEL[e.os] || '기기'} · ${e.online ? 'TailDesk 없음' : '오프라인'}`)),
      h(`span.dot${e.online ? '.on' : ''}`),
    );
  }

  function sigOf(e: HostEntry): string {
    // 시간 표시는 분 단위로만 바뀌므로 분으로 반올림해 비교
    // lastActive 는 툴팁에만 쓰이므로 비교에서 뺀다 (활동 중인 세션 때문에 카드가 계속 다시 그려지면 '정말 끊기'가 풀림)
    const minute = Math.floor(Date.now() / 60000);
    const info = e.info ? { ...e.info, sessions: e.info.sessions.map((s) => ({ ...s, lastActive: 0 })) } : null;
    return JSON.stringify([{ ...e, info }, minute]);
  }

  function render(d: Discovery): void {
    const main = d.hosts.filter((e) => e.info || e.saved || e.seed);
    const rest = d.hosts.filter((e) => !(e.info || e.saved || e.seed));

    // 빈 상태 / 안내
    clear(empty);
    if (!main.length) {
      empty.appendChild(
        h(
          'div.empty-box',
          null,
          svg(I.monitor, 'ic big'),
          h('h2', null, d.hosts.length ? 'TailDesk 가 설치된 PC 를 아직 찾지 못했습니다' : '아직 찾은 기기가 없습니다'),
          h(
            'p',
            null,
            d.source === 'none'
              ? '이 화면은 테일넷 기기 목록을 직접 볼 수 없습니다. 위 칸에 TailDesk 에이전트가 설치된 PC 의 주소(테일넷 기기 이름 또는 100.x.y.z)를 추가하면, 그 PC 를 통해 테일넷의 다른 기기도 찾아 드립니다.'
              : '원격으로 볼 PC 에 TailDesk 에이전트를 설치하고 실행해 두세요. 설치돼 있다면 PC 가 켜져 있는지, 테일스케일에 연결돼 있는지 확인해 주세요.',
          ),
        ),
      );
    }

    // 주요 카드 (키로 재사용 → 깜빡임·버튼 상태 유실 방지)
    const seen = new Set<string>();
    main.forEach((e, i) => {
      seen.add(e.key);
      const sig = sigOf(e);
      let slot = cards.get(e.key);
      if (!slot || slot.sig !== sig) {
        const el = hostCard(e);
        if (slot) slot.el.replaceWith(el);
        slot = { el, sig };
        cards.set(e.key, slot);
      }
      if (grid.children[i] !== slot.el) grid.insertBefore(slot.el, grid.children[i] || null);
    });
    for (const [k, slot] of cards) {
      if (!seen.has(k)) {
        slot.el.remove();
        cards.delete(k);
      }
    }

    clear(others);
    for (const e of rest) others.appendChild(compactCard(e));
    othersBox.hidden = rest.length === 0;
    (othersBox.firstElementChild as HTMLElement).textContent = `다른 테일넷 기기 ${rest.length}대 (TailDesk 없음·오프라인)`;

    renderSource();
  }

  function renderSource(): void {
    const sl = serverStatusLine();
    serverLine.textContent = sl.text;
    serverLine.className = `dash-server ${sl.level}`;
    if (!last) {
      sourceLine.textContent = '테일넷 기기를 찾는 중…';
      return;
    }
    const ago = Math.round((Date.now() - lastAt) / 1000);
    sourceLine.textContent = `${last.sourceLabel} · ${ago < 2 ? '방금' : `${ago}초 전`} 갱신 · 5초마다 자동 갱신`;
  }

  async function refresh(manual = false): Promise<void> {
    if (disposed) return;
    clearTimeout(timer);
    if (busy) return;
    busy = true;
    refreshBtn.classList.add('spin');
    if (firstLoad) {
      sourceLine.textContent = '테일넷 기기를 찾는 중…';
      grid.appendChild(h('div.card.skeleton'));
    }
    try {
      const d = await discover();
      if (disposed) return;
      if (firstLoad) clear(grid);
      firstLoad = false;
      last = d;
      lastAt = Date.now();
      render(d);
    } catch (e) {
      if (manual) toast(`목록을 가져오지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    } finally {
      busy = false;
      refreshBtn.classList.remove('spin');
      schedule();
    }
  }

  function schedule(): void {
    clearTimeout(timer);
    if (disposed) return;
    timer = window.setTimeout(() => {
      if (document.hidden) schedule();
      else void refresh();
    }, REFRESH_MS);
  }

  const tick = window.setInterval(renderSource, 1000);
  const onVis = () => {
    if (!document.hidden && Date.now() - lastAt > REFRESH_MS) void refresh();
  };
  document.addEventListener('visibilitychange', onVis);
  document.title = 'TailDesk';
  void refresh();

  return () => {
    disposed = true;
    clearTimeout(timer);
    clearInterval(tick);
    document.removeEventListener('visibilitychange', onVis);
  };
}
