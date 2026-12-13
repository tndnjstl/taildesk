// TailDesk 웹 클라이언트 진입점 — 해시 라우팅.
//   #/                     대시보드
//   #/view/<호스트>         뷰어 (호스트 = hp-windows | 100.x.y.z | 127.0.0.1:47810 …)
//   #/view/<호스트>?viewOnly=1
import './styles.css';
import { mountDashboard } from './dashboard';
import { normHost } from './hosts';
import { mountViewer } from './viewer/viewer';

const root = document.getElementById('app')!;
let unmount: (() => void) | null = null;
let current = '';

function parseRoute(): { kind: 'dash' } | { kind: 'view'; key: string; viewOnly: boolean } {
  const raw = location.hash.replace(/^#\/?/, '');
  const [path, query = ''] = raw.split('?');
  const m = /^view\/(.+)$/.exec(path);
  if (m) {
    let host = m[1];
    try {
      host = decodeURIComponent(host);
    } catch {
      /* 그대로 */
    }
    const key = normHost(host);
    if (key) {
      const q = new URLSearchParams(query);
      const vo = q.get('viewOnly');
      return { kind: 'view', key, viewOnly: vo === '1' || vo === 'true' };
    }
  }
  return { kind: 'dash' };
}

function route(): void {
  const r = parseRoute();
  const sig = r.kind === 'view' ? `view:${r.key}:${r.viewOnly}` : 'dash';
  if (sig === current) return;
  current = sig;
  unmount?.();
  unmount = null;
  document.body.classList.toggle('in-viewer', r.kind === 'view');
  if (r.kind === 'view') unmount = mountViewer(root, r.key, r.viewOnly);
  else {
    if (location.hash && location.hash !== '#/') history.replaceState(null, '', '#/');
    unmount = mountDashboard(root);
  }
}

window.addEventListener('hashchange', route);
route();
