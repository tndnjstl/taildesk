// 작은 DOM 도우미 + 토스트 + 시간 표시.

type Child = Node | string | number | null | undefined | false | Child[];
type Attrs = Record<string, unknown> & { class?: string; style?: string | Partial<CSSStyleDeclaration> };

/** h('button.btn.primary', {onclick}, '연결') */
export function h<K extends keyof HTMLElementTagNameMap>(tag: K | `${K}.${string}`, attrs?: Attrs | null, ...children: Child[]): HTMLElementTagNameMap[K];
export function h(tag: string, attrs?: Attrs | null, ...children: Child[]): HTMLElement {
  const [name, ...classes] = tag.split('.');
  const el = document.createElement(name || 'div');
  if (classes.length) el.className = classes.join(' ');
  if (attrs) {
    for (const [k, v] of Object.entries(attrs)) {
      if (v === undefined || v === null || v === false) continue;
      if (k === 'class') el.className = [el.className, v].filter(Boolean).join(' ');
      else if (k === 'style' && typeof v === 'object') Object.assign(el.style, v);
      else if (k.startsWith('on') && typeof v === 'function') el.addEventListener(k.slice(2), v as EventListener);
      else if (k === 'html') el.innerHTML = String(v);
      else if (v === true) el.setAttribute(k, '');
      else if (k in el && typeof v !== 'string') (el as unknown as Record<string, unknown>)[k] = v;
      else el.setAttribute(k, String(v));
    }
  }
  append(el, children);
  return el;
}

function append(el: Node, children: Child[]): void {
  for (const c of children) {
    if (c === null || c === undefined || c === false) continue;
    if (Array.isArray(c)) append(el, c);
    else el.appendChild(typeof c === 'string' || typeof c === 'number' ? document.createTextNode(String(c)) : c);
  }
}

/** 인라인 SVG 문자열 → 요소 */
export function svg(markup: string, cls = 'ic'): SVGElement {
  const t = document.createElement('template');
  t.innerHTML = markup.trim();
  const el = t.content.firstElementChild as SVGElement;
  el.classList.add(...cls.split(' ').filter(Boolean));
  el.setAttribute('aria-hidden', 'true');
  return el;
}

export function clear(el: Element): void {
  while (el.firstChild) el.removeChild(el.firstChild);
}

// ── 토스트 ─────────────────────────────────────────────────

let toastRoot: HTMLElement | null = null;

export interface ToastOpts {
  level?: 'info' | 'ok' | 'warn' | 'error' | string;
  ms?: number;
  action?: { label: string; run: () => void };
}

export function toast(text: string, opts: ToastOpts = {}): () => void {
  if (!toastRoot || !toastRoot.isConnected) {
    toastRoot = h('div.toasts', { role: 'status', 'aria-live': 'polite' });
    document.body.appendChild(toastRoot);
  }
  const level = opts.level || 'info';
  const el = h(
    `div.toast.${level}`,
    null,
    h('span.toast-text', null, text),
    opts.action &&
      h(
        'button.toast-act',
        {
          onclick: () => {
            opts.action!.run();
            close();
          },
        },
        opts.action.label,
      ),
    h('button.toast-x', { 'aria-label': '닫기', onclick: () => close() }, '×'),
  );
  toastRoot.appendChild(el);
  // 너무 많이 쌓이지 않게
  while (toastRoot.children.length > 4) toastRoot.firstElementChild?.remove();
  const ms = opts.ms ?? (level === 'error' ? 7000 : 3500);
  const timer = ms > 0 ? setTimeout(() => close(), ms) : 0;
  function close() {
    clearTimeout(timer);
    el.classList.add('out');
    setTimeout(() => el.remove(), 200);
  }
  return close;
}

// ── 시간 ───────────────────────────────────────────────────

export function sinceText(ms: number): string {
  if (!ms) return '';
  const s = Math.max(0, Math.round((Date.now() - ms) / 1000));
  if (s < 45) return '방금 전부터';
  const m = Math.round(s / 60);
  if (m < 60) return `${m}분 전부터`;
  const hh = Math.floor(m / 60);
  const mm = m % 60;
  if (hh < 24) return mm ? `${hh}시간 ${mm}분 전부터` : `${hh}시간 전부터`;
  return `${Math.floor(hh / 24)}일 전부터`;
}

export function clockText(ms: number): string {
  if (!ms) return '';
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, '0');
  return `${d.getMonth() + 1}/${d.getDate()} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

export function bytesText(n: number): string {
  if (n < 1024) return `${n} B`;
  if (n < 1024 ** 2) return `${(n / 1024).toFixed(1)} KB`;
  if (n < 1024 ** 3) return `${(n / 1024 ** 2).toFixed(1)} MB`;
  return `${(n / 1024 ** 3).toFixed(2)} GB`;
}

/** 클릭 이벤트 안에서 호출: navigator.clipboard 가 없거나 막힌 곳(비보안 컨텍스트)용 복사 */
export async function copyText(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard && window.isSecureContext) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    /* 아래 대체 방법 */
  }
  const ta = h('textarea', { style: 'position:fixed;left:-9999px;top:0;opacity:0' }) as HTMLTextAreaElement;
  ta.value = text;
  document.body.appendChild(ta);
  ta.select();
  let ok = false;
  try {
    ok = document.execCommand('copy');
  } catch {
    ok = false;
  }
  ta.remove();
  return ok;
}
