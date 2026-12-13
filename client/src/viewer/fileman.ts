// 원격 파일 관리자 (fs 채널): 빠른 위치·드라이브, 경로 표시줄, 정렬, 여러 개 선택, 내려받기(여러 개·폴더는 zip),
// 올리기(지금 폴더로), 새 폴더·이름 바꾸기·삭제(휴지통 기본). 보기 전용이면 목록·내려받기만.
// 넓은 화면에선 오른쪽 큰 창, 좁은 화면(모바일)에선 전체 화면.
import { bytesText, clear, h, svg, toast } from '../dom';
import { I } from '../icons';
import type { FsEntry, FsPlace } from '../proto';
import { ask, prompt } from './dialog';
import { uploadText } from './files';
import { FsError, type Download, type Listing, type Places } from './fsclient';
import { blobDownloadBroken, canPickSave, pickSaveTarget, safeName } from './save';
import type { Viewer } from './viewer';

type SortKey = 'name' | 'size' | 'mtime';

/** 한 번에 그리는 최대 행 수 (더 보기로 늘림) */
const RENDER_STEP = 2000;

interface Row {
  name: string;
  path: string;
  e: FsEntry;
  el?: HTMLElement;
}

const collator = new Intl.Collator('ko', { numeric: true, sensitivity: 'base' });

export class FileManager {
  readonly el: HTMLElement;
  shown = false;
  private places: Places | null = null;
  /** 지금 폴더 ('' = 최상위: 드라이브·볼륨 목록) */
  private cwd = '';
  private listing: Listing | null = null;
  private rows: Row[] = [];
  private loading = false;
  private error = '';
  private sel = new Set<string>();
  private anchor = -1;
  private sort: SortKey = 'name';
  private asc = true;
  private showHidden = false;
  private editingPath = false;
  private filter = '';
  private limit = RENDER_STEP;
  private loadSeq = 0;
  private seenDone = new Set<string>();
  private started = false;
  private cleanups: (() => void)[] = [];
  private fileInput: HTMLInputElement;

  private headSub: HTMLElement;
  private placesEl: HTMLElement;
  private pathEl: HTMLElement;
  private actionsEl: HTMLElement;
  private listHead: HTMLElement;
  private listEl: HTMLElement;
  private statusEl: HTMLElement;
  private transfersEl: HTMLElement;
  private hiddenBtn: HTMLButtonElement;

  constructor(private readonly v: Viewer) {
    this.fileInput = h('input', { type: 'file', multiple: true, hidden: true }) as HTMLInputElement;
    this.fileInput.addEventListener('change', () => {
      const files = Array.from(this.fileInput.files || []);
      this.fileInput.value = '';
      if (files.length) this.upload(files);
    });
    this.headSub = h('span.fm-sub');
    this.hiddenBtn = h('button.icon-btn.sm', { type: 'button', title: '숨김 항목 보기', 'aria-label': '숨김 항목 보기', onclick: () => this.toggleHidden() }, svg(I.hidden)) as HTMLButtonElement;
    this.placesEl = h('div.fm-places', { role: 'navigation', 'aria-label': '빠른 위치' });
    this.pathEl = h('div.fm-path');
    this.actionsEl = h('div.fm-actions');
    this.listHead = h('div.fm-row.fm-headrow', { role: 'row' });
    this.listEl = h('div.fm-list', { role: 'grid', tabindex: '0', 'aria-label': '파일 목록' });
    this.statusEl = h('div.fm-status', { role: 'status' });
    this.transfersEl = h('div.fm-transfers');
    this.el = h(
      'div.side-panel.fm',
      { hidden: true, role: 'dialog', 'aria-label': '원격 파일' },
      h(
        'div.fm-head',
        null,
        svg(I.folderOpen),
        h('h3', null, '원격 파일', this.headSub),
        this.hiddenBtn,
        h('button.icon-btn.sm', { type: 'button', title: '새로 고침', 'aria-label': '새로 고침', onclick: () => void this.reload() }, svg(I.refresh)),
        h('button.icon-btn.sm', { type: 'button', title: '닫기', 'aria-label': '닫기', onclick: () => this.hide() }, svg(I.x)),
      ),
      this.placesEl,
      this.pathEl,
      this.actionsEl,
      h('div.fm-table', null, this.listHead, this.listEl),
      this.statusEl,
      this.transfersEl,
      this.fileInput,
    );
    // 원격 화면 쪽 처리(포인터·드롭)로 새지 않게
    this.el.addEventListener('pointerdown', (e) => e.stopPropagation());
    this.el.addEventListener('keydown', (e) => this.onKey(e));
    this.setupDrop();
    this.cleanups.push(v.fs.onChange(() => this.scheduleTransfers()));
    this.cleanups.push(v.files.onChange(() => this.onUploadsChanged()));
    this.cleanups.push(
      v.fs.onOpenChange((open) => {
        // 다시 연결되면 보던 폴더를 새로 읽음
        if (open && this.shown) void this.reload();
        this.renderActions();
      }),
    );
  }

  destroy(): void {
    for (const c of this.cleanups) c();
  }

  toggle(): void {
    if (this.shown) this.hide();
    else this.show();
  }

  show(): void {
    this.shown = true;
    this.el.hidden = false;
    this.v.el.classList.add('fm-open');
    this.v.toolbar.update();
    if (!this.started) {
      this.started = true;
      void this.start();
    } else this.render();
    setTimeout(() => this.listEl.focus({ preventScroll: true }), 0);
  }

  hide(): void {
    this.shown = false;
    this.el.hidden = true;
    this.v.el.classList.remove('fm-open');
    this.v.toolbar.update();
    this.v.focusStage();
  }

  /** 보기 전용 바뀜 등 */
  refreshUi(): void {
    if (this.shown) this.renderActions();
  }

  // ── 불러오기 ─────────────────────────────────────────────

  private async start(): Promise<void> {
    this.loading = true;
    this.render();
    try {
      this.places = await this.v.fs.places();
      this.headSub.textContent = this.places.user ? ` · ${this.places.user}` : '';
      await this.go(this.places.home);
    } catch (e) {
      this.started = false;
      this.loading = false;
      this.error = (e as Error).message;
      this.render();
    }
  }

  private async reload(): Promise<void> {
    if (!this.places) {
      this.started = true;
      return this.start();
    }
    await this.go(this.cwd, true);
  }

  /** 폴더 열기 ('' = 최상위) */
  async go(path: string, keepSel = false): Promise<void> {
    const seq = ++this.loadSeq;
    this.editingPath = false;
    if (!path) {
      this.cwd = '';
      this.listing = null;
      this.error = '';
      this.loading = false;
      this.setRows();
      if (!keepSel) this.sel.clear();
      this.render();
      return;
    }
    this.loading = true;
    this.error = '';
    if (!keepSel) {
      this.sel.clear();
      this.filter = '';
    }
    this.renderStatus();
    this.renderPath(path);
    this.renderActions();
    try {
      const l = await this.v.fs.list(path);
      if (seq !== this.loadSeq) return;
      this.listing = l;
      this.cwd = l.path;
      this.limit = RENDER_STEP;
      this.setRows();
      // 사라진 항목은 선택에서 빼기
      const names = new Set(this.rows.map((r) => r.name));
      for (const n of [...this.sel]) if (!names.has(n)) this.sel.delete(n);
    } catch (e) {
      if (seq !== this.loadSeq) return;
      const code = (e as FsError).code;
      this.error = (e as Error).message || '열 수 없습니다';
      if (!this.listing || code === 'notFound') {
        // 처음이거나 폴더가 사라짐: 경로는 바꾸되 빈 목록
        this.cwd = path;
        this.listing = { path, entries: [], truncated: false };
        this.setRows();
      }
      toast(`폴더를 열지 못했습니다: ${this.error}`, { level: 'warn' });
    } finally {
      if (seq === this.loadSeq) {
        this.loading = false;
        this.render();
      }
    }
  }

  private setRows(): void {
    if (!this.cwd) {
      const roots = this.places?.roots || [];
      this.rows = roots.map((p) => ({ name: p.name, path: p.path, e: { name: p.name, dir: true, size: 0, mtime: 0 } }));
      return;
    }
    const l = this.listing;
    const sep = this.sep;
    this.rows = (l?.entries || []).map((e) => ({ name: e.name, path: join(l!.path, e.name, sep), e }));
    this.sortRows();
  }

  private sortRows(): void {
    const dir = this.asc ? 1 : -1;
    const k = this.sort;
    this.rows.sort((a, b) => {
      if (a.e.dir !== b.e.dir) return a.e.dir ? -1 : 1;
      let c = 0;
      if (k === 'size') c = a.e.size - b.e.size;
      else if (k === 'mtime') c = a.e.mtime - b.e.mtime;
      if (c === 0) c = collator.compare(a.name, b.name);
      return c * dir;
    });
  }

  private get sep(): string {
    return this.places?.sep || '/';
  }

  /** 지금 보이는 행 (숨김·거르기 반영) */
  private visible(): Row[] {
    const f = this.filter.trim().toLowerCase();
    return this.rows.filter((r) => (this.showHidden || !r.e.hidden) && (!f || r.name.toLowerCase().includes(f)));
  }

  private selected(): Row[] {
    return this.rows.filter((r) => this.sel.has(r.name));
  }

  // ── 그리기 ───────────────────────────────────────────────

  private render(): void {
    if (!this.shown) return;
    this.renderPlaces();
    this.renderPath(this.cwd);
    this.renderActions();
    this.renderHead();
    this.renderList();
    this.renderStatus();
    this.renderTransfers();
    this.hiddenBtn.classList.toggle('on', this.showHidden);
  }

  private renderPlaces(): void {
    const p = this.places;
    if (!p) {
      clear(this.placesEl);
      return;
    }
    const chip = (pl: FsPlace) => {
      const icon = pl.kind === 'home' ? I.home : pl.kind === 'desktop' ? I.monitor : pl.kind === 'documents' ? I.doc : pl.kind === 'downloads' ? I.download : I.drive;
      const on = sameDir(this.cwd, pl.path, this.sep);
      return h(`button.fm-chip${on ? '.on' : ''}`, { type: 'button', title: pl.path, onclick: () => void this.go(pl.path) }, svg(icon), h('span', null, pl.name));
    };
    this.placesEl.replaceChildren(
      ...p.places.map(chip),
      ...(p.roots.length ? [h('span.fm-chip-sep')] : []),
      ...(p.roots.length > 1 || this.sep === '\\' ? p.roots.map(chip) : []),
      h(`button.fm-chip${!this.cwd ? '.on' : ''}`, { type: 'button', title: this.sep === '\\' ? '드라이브 목록' : '볼륨 목록', onclick: () => void this.go('') }, svg(I.drive), h('span', null, this.sep === '\\' ? '내 PC' : '컴퓨터')),
    );
  }

  private renderPath(path: string): void {
    const up = h('button.icon-btn.sm', { type: 'button', title: '위 폴더', 'aria-label': '위 폴더', disabled: !path, onclick: () => this.goUp() }, svg(I.arrowUp));
    if (this.editingPath) {
      const input = h('input.input.fm-pathinput', { type: 'text', value: path, spellcheck: false, autocomplete: 'off', 'aria-label': '경로' }) as HTMLInputElement;
      input.addEventListener('keydown', (e) => {
        if (e.key === 'Enter' && !e.isComposing) {
          e.preventDefault();
          const v = input.value.trim();
          this.editingPath = false;
          void this.go(v);
        } else if (e.key === 'Escape') {
          e.preventDefault();
          e.stopPropagation();
          this.editingPath = false;
          this.renderPath(this.cwd);
        }
      });
      input.addEventListener('blur', () => {
        if (this.editingPath) {
          this.editingPath = false;
          this.renderPath(this.cwd);
        }
      });
      this.pathEl.replaceChildren(up, input);
      setTimeout(() => {
        input.focus();
        input.select();
      }, 0);
      return;
    }
    const cr = crumbs(path, this.sep);
    const crumbsEl = h(
      'div.fm-crumbs',
      { title: '눌러서 경로 직접 입력', onclick: (e: Event) => e.target === crumbsEl && this.editPath() },
      h('button.fm-crumb', { type: 'button', onclick: () => void this.go('') }, this.sep === '\\' ? '내 PC' : '컴퓨터'),
      ...cr.map((c, i) => [h('span.fm-crumb-sep', null, '›'), h(`button.fm-crumb${i === cr.length - 1 ? '.cur' : ''}`, { type: 'button', title: c.path, onclick: () => void this.go(c.path) }, c.label)]),
    );
    this.pathEl.replaceChildren(up, crumbsEl, h('button.icon-btn.sm', { type: 'button', title: '경로 입력', 'aria-label': '경로 입력', onclick: () => this.editPath() }, svg(I.edit)));
    // 마지막 부분이 보이게
    requestAnimationFrame(() => (crumbsEl.scrollLeft = crumbsEl.scrollWidth));
  }

  private editPath(): void {
    this.editingPath = true;
    this.renderPath(this.cwd);
  }

  private renderActions(): void {
    const v = this.v;
    const ro = v.viewOnly;
    const sel = this.selected();
    const inDir = !!this.cwd;
    const online = v.fs.open;
    const btn = (icon: string, label: string, run: () => void, opts: { disabled?: boolean; primary?: boolean; hidden?: boolean; cls?: string } = {}): HTMLElement[] =>
      opts.hidden ? [] : [h(`button.btn.sm${opts.primary ? '.primary' : '.ghost'}${opts.cls || ''}`, { type: 'button', disabled: !!opts.disabled || !online, onclick: run, title: label }, svg(icon), h('span', null, label))];
    const filter = h('input.input.fm-filter', { type: 'search', placeholder: '이 폴더에서 찾기', value: this.filter, 'aria-label': '이 폴더에서 찾기' }) as HTMLInputElement;
    filter.addEventListener('input', () => {
      this.filter = filter.value;
      this.limit = RENDER_STEP;
      this.renderList();
      this.renderStatus();
    });
    this.actionsEl.replaceChildren(
      ...btn(I.download, sel.length > 1 || sel.some((r) => r.e.dir) ? '내려받기(zip)' : '내려받기', () => void this.download(), { disabled: !sel.length || !inDir, primary: true }),
      ...btn(I.upload, '올리기', () => this.fileInput.click(), { disabled: !inDir || this.loading, hidden: ro }),
      ...btn(I.folderPlus, '새 폴더', () => void this.mkdir(), { disabled: !inDir || this.loading, hidden: ro }),
      ...btn(I.edit, '이름 바꾸기', () => void this.rename(), { disabled: sel.length !== 1 || !inDir, hidden: ro }),
      ...btn(I.trash, '삭제', () => void this.remove(), { disabled: !sel.length || !inDir, hidden: ro, cls: '.fm-del' }),
      h('span.fm-grow'),
      ...(inDir ? [filter] : []),
    );
    if (ro) this.actionsEl.append(h('span.fm-ro', null, svg(I.eye), '보기 전용: 목록·내려받기만'));
  }

  private renderHead(): void {
    const col = (k: SortKey, label: string, cls: string) =>
      h(
        `button.fm-col.${cls}${this.sort === k ? '.on' : ''}`,
        {
          type: 'button',
          onclick: () => {
            if (this.sort === k) this.asc = !this.asc;
            else {
              this.sort = k;
              this.asc = k === 'name';
            }
            this.sortRows();
            this.renderHead();
            this.renderList();
          },
        },
        label,
        this.sort === k ? h('span.fm-arrow', null, this.asc ? '▲' : '▼') : null,
      );
    const vis = this.visible();
    const all = h('input.fm-check', { type: 'checkbox', 'aria-label': '모두 선택', title: '모두 선택' }) as HTMLInputElement;
    all.checked = vis.length > 0 && vis.every((r) => this.sel.has(r.name));
    all.indeterminate = !all.checked && vis.some((r) => this.sel.has(r.name));
    all.disabled = !this.cwd;
    all.addEventListener('change', () => {
      if (all.checked) for (const r of vis) this.sel.add(r.name);
      else this.sel.clear();
      this.selectionChanged();
    });
    this.listHead.replaceChildren(h('span.fm-cell.c-check', null, all), col('name', '이름', 'c-name'), col('size', '크기', 'c-size'), col('mtime', '수정한 날짜', 'c-time'));
  }

  private renderList(): void {
    const vis = this.visible();
    const frag = document.createDocumentFragment();
    if (!vis.length) {
      const msg = this.loading ? '불러오는 중…' : this.error && !this.rows.length ? this.error : this.filter ? '찾는 항목이 없습니다' : this.cwd ? '빈 폴더입니다' : '드라이브 정보를 기다리는 중…';
      frag.appendChild(h('div.fm-empty', null, msg));
    }
    const n = Math.min(vis.length, this.limit);
    for (let i = 0; i < n; i++) frag.appendChild(this.rowEl(vis[i], i));
    if (vis.length > n) {
      frag.appendChild(
        h(
          'button.btn.sm.ghost.fm-more',
          {
            type: 'button',
            onclick: () => {
              this.limit += RENDER_STEP * 2;
              this.renderList();
            },
          },
          `${(vis.length - n).toLocaleString()}개 더 보기`,
        ),
      );
    }
    this.listEl.replaceChildren(frag);
    this.listEl.classList.toggle('loading', this.loading);
  }

  private rowEl(r: Row, index: number): HTMLElement {
    const e = r.e;
    const sel = this.sel.has(r.name);
    const check = h('input.fm-check', { type: 'checkbox', 'aria-label': `${r.name} 선택`, tabindex: '-1' }) as HTMLInputElement;
    check.checked = sel;
    check.disabled = !this.cwd;
    check.addEventListener('click', (ev) => {
      ev.stopPropagation();
      this.toggleSel(r, index, ev.shiftKey);
    });
    const icon = !this.cwd ? I.drive : e.dir ? I.folder : isImage(r.name) ? I.image : I.file;
    const el = h(
      `div.fm-row${sel ? '.sel' : ''}${e.hidden ? '.hid' : ''}${e.dir ? '.dir' : ''}`,
      { role: 'row', 'data-name': r.name, title: r.path },
      h('span.fm-cell.c-check', null, check),
      h('span.fm-cell.c-name', null, svg(icon, `ic ${e.dir ? 'fm-ic-dir' : 'fm-ic-file'}`), h('span.fm-name', null, r.name), e.link ? svg(I.linkSmall, 'ic fm-ic-link') : null),
      h('span.fm-cell.c-size', null, e.dir ? '' : bytesText(e.size)),
      h('span.fm-cell.c-time', null, e.mtime ? timeText(e.mtime) : ''),
    );
    el.addEventListener('click', (ev) => this.onRowClick(r, index, ev));
    el.addEventListener('dblclick', (ev) => {
      ev.preventDefault();
      this.open(r);
    });
    r.el = el;
    return el;
  }

  private onRowClick(r: Row, index: number, ev: MouseEvent): void {
    if (!this.cwd) {
      // 드라이브 목록: 바로 열기
      this.open(r);
      return;
    }
    if (this.v.touchUi) {
      // 터치: 폴더는 열고 파일은 선택 (여러 개 선택 중이면 선택 토글)
      if (r.e.dir && this.sel.size === 0) this.open(r);
      else this.toggleSel(r, index, false);
      return;
    }
    if (ev.shiftKey && this.anchor >= 0) {
      const vis = this.visible();
      const [a, b] = [Math.min(this.anchor, index), Math.max(this.anchor, index)];
      if (!(ev.ctrlKey || ev.metaKey)) this.sel.clear();
      for (let i = a; i <= b; i++) if (vis[i]) this.sel.add(vis[i].name);
    } else if (ev.ctrlKey || ev.metaKey) {
      if (this.sel.has(r.name)) this.sel.delete(r.name);
      else this.sel.add(r.name);
      this.anchor = index;
    } else {
      this.sel.clear();
      this.sel.add(r.name);
      this.anchor = index;
    }
    this.selectionChanged();
  }

  private toggleSel(r: Row, index: number, range: boolean): void {
    if (range && this.anchor >= 0) {
      const vis = this.visible();
      const [a, b] = [Math.min(this.anchor, index), Math.max(this.anchor, index)];
      for (let i = a; i <= b; i++) if (vis[i]) this.sel.add(vis[i].name);
    } else {
      if (this.sel.has(r.name)) this.sel.delete(r.name);
      else this.sel.add(r.name);
      this.anchor = index;
    }
    this.selectionChanged();
  }

  /** 선택만 바뀜: 행 클래스·체크만 고치고 동작 막대 갱신 */
  private selectionChanged(): void {
    for (const r of this.rows) {
      if (!r.el || !r.el.isConnected) continue;
      const on = this.sel.has(r.name);
      r.el.classList.toggle('sel', on);
      const c = r.el.querySelector('input.fm-check') as HTMLInputElement | null;
      if (c) c.checked = on;
    }
    this.renderHead();
    this.renderActions();
    this.renderStatus();
  }

  private renderStatus(): void {
    if (!this.shown) return;
    const vis = this.visible();
    const dirs = vis.filter((r) => r.e.dir).length;
    const files = vis.length - dirs;
    const sel = this.selected();
    const selBytes = sel.reduce((s, r) => s + (r.e.dir ? 0 : r.e.size), 0);
    const parts: string[] = [];
    if (this.loading) parts.push('불러오는 중…');
    else if (!this.v.fs.open) parts.push('연결을 기다리는 중…');
    else if (!this.cwd) parts.push(`${this.sep === '\\' ? '드라이브' : '볼륨'} ${vis.length}개`);
    else {
      parts.push(`폴더 ${dirs.toLocaleString()} · 파일 ${files.toLocaleString()}`);
      const hiddenN = this.rows.filter((r) => r.e.hidden).length;
      if (!this.showHidden && hiddenN) parts.push(`숨김 ${hiddenN.toLocaleString()}`);
      if (sel.length) parts.push(`선택 ${sel.length.toLocaleString()}${selBytes ? ` (${bytesText(selBytes)})` : ''}`);
      if (this.listing?.truncated) parts.push('항목이 너무 많아 일부만 보입니다');
    }
    this.statusEl.textContent = parts.join(' · ');
  }

  private renderTransfers(): void {
    if (!this.shown) return;
    const dls = this.v.fs.downloads.slice().reverse();
    const ups = this.v.files.list.slice().reverse();
    if (!dls.length && !ups.length) {
      clear(this.transfersEl);
      this.transfersEl.hidden = true;
      return;
    }
    this.transfersEl.hidden = false;
    const anyDone = dls.some((d) => !d.active) || ups.some((u) => u.state === 'done' || u.state === 'error' || u.state === 'canceled');
    this.transfersEl.replaceChildren(
      h(
        'div.fm-tr-head',
        null,
        h('span', null, '전송'),
        anyDone &&
          h(
            'button.btn.sm.ghost',
            {
              type: 'button',
              onclick: () => {
                this.v.fs.clearDone();
                this.v.files.clearDone();
              },
            },
            '끝난 항목 지우기',
          ),
      ),
      ...dls.map((d) => this.dlEl(d)),
      ...ups.map((u) => {
        const pct = u.file.size ? Math.min(100, (u.sent / u.file.size) * 100) : u.state === 'done' ? 100 : 0;
        return h(
          `div.upload.${u.state}`,
          null,
          h('div.up-ic', null, svg(u.state === 'done' ? I.check : u.state === 'error' ? I.alert : I.upload)),
          h(
            'div.up-text',
            null,
            h('div.up-name', { title: u.file.name }, u.file.name),
            h('div.up-sub', null, uploadText(u)),
            (u.state === 'sending' || u.state === 'waiting') && h('div.progress', null, h('div.bar', { style: `width:${pct.toFixed(1)}%` })),
          ),
          (u.state === 'queued' || u.state === 'sending') && h('button.icon-btn.sm', { type: 'button', 'aria-label': '취소', title: '취소', onclick: () => this.v.files.cancel(u.id) }, svg(I.x)),
        );
      }),
    );
  }

  private trTimer = 0;

  /** 조각마다 오는 진행 알림을 모아서 그리기 */
  private scheduleTransfers(): void {
    if (!this.shown || this.trTimer) return;
    this.trTimer = window.setTimeout(() => {
      this.trTimer = 0;
      this.renderTransfers();
    }, 150);
  }

  private dlEl(d: Download): HTMLElement {
    const name = d.info?.name || d.label;
    const p = d.progress;
    const secs = ((d.finishedAt || performance.now()) - d.startedAt) / 1000;
    const rate = secs > 0.5 ? d.received / secs : 0;
    const total = d.info?.size ?? d.info?.total ?? 0;
    let sub = '';
    switch (d.state) {
      case 'starting':
        sub = '준비 중…';
        break;
      case 'running':
        sub = `${p >= 0 ? `${Math.floor(p * 100)}% · ` : ''}${bytesText(d.received)}${total ? ` / ${d.info?.zip ? '약 ' : ''}${bytesText(total)}` : ''}${rate ? ` · ${bytesText(rate)}/s` : ''}`;
        break;
      case 'saving':
        sub = '저장하는 중…';
        break;
      case 'done':
        sub = `완료 · ${bytesText(d.received)}${d.skipped.length ? ` · 읽지 못한 항목 ${d.skipped.length}개 빠짐` : ''}`;
        break;
      case 'canceled':
        sub = '취소됨';
        break;
      case 'error':
        sub = `실패: ${d.error}`;
        break;
    }
    const st = d.state === 'done' ? 'done' : d.state === 'error' ? 'error' : d.state === 'canceled' ? 'canceled' : 'sending';
    return h(
      `div.upload.${st}`,
      null,
      h('div.up-ic', null, svg(d.state === 'done' ? I.check : d.state === 'error' ? I.alert : d.state === 'canceled' ? I.x : I.download)),
      h('div.up-text', null, h('div.up-name', { title: name }, name), h('div.up-sub', { title: d.skipped.join('\n') }, sub), d.active && h('div.progress', null, h('div.bar', { style: `width:${p >= 0 ? (p * 100).toFixed(1) : 100}%` }))),
      d.active && h('button.icon-btn.sm', { type: 'button', 'aria-label': '취소', title: '취소', onclick: () => d.cancel() }, svg(I.x)),
    );
  }

  // ── 동작 ─────────────────────────────────────────────────

  private open(r: Row): void {
    if (r.e.dir) void this.go(r.path);
    else {
      this.sel.clear();
      this.sel.add(r.name);
      this.selectionChanged();
      void this.download();
    }
  }

  private goUp(): void {
    if (!this.cwd) return;
    const parent = this.listing?.parent;
    const from = baseName(this.cwd, this.sep);
    void this.go(parent || '').then(() => {
      // 올라온 폴더를 선택해 둠
      if (from && this.rows.some((r) => r.name === from)) {
        this.sel.clear();
        this.sel.add(from);
        this.selectionChanged();
        this.scrollTo(from);
      }
    });
  }

  private toggleHidden(): void {
    this.showHidden = !this.showHidden;
    this.hiddenBtn.classList.toggle('on', this.showHidden);
    this.hiddenBtn.title = this.showHidden ? '숨김 항목 감추기' : '숨김 항목 보기';
    this.renderList();
    this.renderHead();
    this.renderStatus();
  }

  private scrollTo(name: string): void {
    const r = this.rows.find((x) => x.name === name);
    r?.el?.scrollIntoView({ block: 'nearest' });
  }

  private async download(): Promise<void> {
    const sel = this.selected();
    if (!sel.length || !this.cwd) return;
    const single = sel.length === 1 && !sel[0].e.dir;
    const base = sel.length === 1 ? sel[0].name : baseName(this.cwd, this.sep) || 'files';
    const name = safeName(single ? sel[0].name : `${base}.zip`);
    if (blobDownloadBroken()) toast('안드로이드 앱에서는 받은 파일을 저장하지 못할 수 있습니다. 문제가 있으면 브라우저(크롬)에서 열어 주세요.', { level: 'warn', ms: 6000 });
    // 사용자 동작(클릭) 안에서 바로 저장 위치를 물어야 한다
    const target = await pickSaveTarget(name, single ? undefined : 'application/zip');
    if (!target) return;
    const d = this.v.fs.download(
      sel.map((r) => r.path),
      single ? undefined : name.replace(/\.zip$/i, ''),
      name,
      target,
    );
    if (target.kind === 'memory' && !canPickSave()) {
      const size = single ? sel[0].e.size : 0;
      if (size > 512 * 1024 * 1024) toast('큰 파일은 다 받을 때까지 메모리에 모았다가 저장합니다. 브라우저가 느려질 수 있습니다.', { level: 'warn', ms: 6000 });
    }
    await d.done;
    if (d.state === 'done') {
      const where = target.kind === 'memory' ? ' — 브라우저의 다운로드 폴더를 확인하세요' : '';
      toast(`${d.info?.name || name} 저장했습니다${where}`, { level: 'ok', ms: 5000 });
      if (d.skipped.length) toast(`읽지 못한 항목 ${d.skipped.length}개는 빠졌습니다 (zip 안의 TailDesk-건너뛴-항목.txt 참고)`, { level: 'warn', ms: 8000 });
    } else if (d.state === 'error') toast(`내려받기 실패: ${d.error}`, { level: 'error' });
  }

  private upload(files: File[]): void {
    if (this.v.viewOnly) return this.v.toastViewOnly();
    if (!this.cwd || this.loading) {
      toast(this.loading ? '폴더를 여는 중입니다. 잠시 뒤 다시 올려 주세요.' : '먼저 올릴 폴더를 여세요', { level: 'warn' });
      return;
    }
    this.v.files.add(files, this.cwd);
    this.renderTransfers();
  }

  private onUploadsChanged(): void {
    // 지금 폴더로 올린 것이 끝나면 목록 새로 고침
    let refresh = false;
    for (const u of this.v.files.list) {
      if (u.state === 'done' && !this.seenDone.has(u.id)) {
        this.seenDone.add(u.id);
        if (u.dir && this.cwd && sameDir(u.dir, this.cwd, this.sep)) refresh = true;
      }
    }
    if (refresh && this.shown) void this.go(this.cwd, true);
    this.renderTransfers();
  }

  private async mkdir(): Promise<void> {
    if (!this.cwd) return;
    const name = await prompt('새 폴더', `${this.cwd} 안에 만들 폴더 이름`, uniqueName('새 폴더', this.rows), '만들기');
    if (!name) return;
    try {
      await this.v.fs.mkdir(this.cwd, name);
      await this.go(this.cwd, true);
      this.sel.clear();
      this.sel.add(name);
      this.selectionChanged();
      this.scrollTo(name);
    } catch (e) {
      toast(`폴더를 만들지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
  }

  private async rename(): Promise<void> {
    const [r] = this.selected();
    if (!r) return;
    const name = await prompt('이름 바꾸기', `'${r.name}' 의 새 이름`, r.name, '바꾸기', !r.e.dir);
    if (!name || name === r.name) return;
    try {
      await this.v.fs.rename(r.path, name);
      await this.go(this.cwd, true);
      this.sel.clear();
      this.sel.add(name);
      this.selectionChanged();
      this.scrollTo(name);
    } catch (e) {
      toast(`이름을 바꾸지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
  }

  private async remove(): Promise<void> {
    const sel = this.selected();
    if (!sel.length) return;
    const what = sel.length === 1 ? `'${sel[0].name}'` : `${sel.length}개 항목`;
    const paths = sel.map((r) => r.path);
    const list = h('ul.dlg-list', null, ...sel.slice(0, 6).map((r) => h('li', null, svg(r.e.dir ? I.folder : I.file), r.name)), sel.length > 6 ? h('li.more', null, `외 ${sel.length - 6}개`) : null);
    const r = await ask({
      title: '삭제',
      text: h('div', null, h('p.dlg-text', null, `${what}을(를) 원격 PC 의 휴지통으로 옮길까요?`), list),
      ok: '휴지통으로',
      alt: { label: '영구 삭제…', danger: true },
    });
    if (!r) return;
    if (r === 'alt') {
      const r2 = await ask({ title: '영구 삭제', text: `${what}을(를) 영구 삭제합니다. 되돌릴 수 없습니다. 계속할까요?`, ok: '영구 삭제', danger: true });
      if (r2 === 'ok') await this.removeNow(paths, false);
      return;
    }
    try {
      const msg = await this.v.fs.remove(paths, true);
      toast(msg || '휴지통으로 옮겼습니다', { level: 'ok' });
    } catch (e) {
      if ((e as FsError).code === 'trashUnavailable') {
        const r2 = await ask({
          title: '휴지통을 쓸 수 없습니다',
          text: `${(e as Error).message}\n\n대신 ${what}을(를) 영구 삭제할까요? 되돌릴 수 없습니다.`,
          ok: '영구 삭제',
          danger: true,
        });
        if (r2 === 'ok') await this.removeNow(paths, false);
        return;
      }
      toast(`지우지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
    await this.go(this.cwd, true);
  }

  private async removeNow(paths: string[], trash: boolean): Promise<void> {
    try {
      const msg = await this.v.fs.remove(paths, trash);
      toast(msg || '지웠습니다', { level: 'ok' });
    } catch (e) {
      toast(`지우지 못했습니다: ${(e as Error).message}`, { level: 'error' });
    }
    await this.go(this.cwd, true);
  }

  private onKey(e: KeyboardEvent): void {
    const t = e.target as HTMLElement;
    if (t.tagName === 'INPUT' && (t as HTMLInputElement).type !== 'checkbox') return;
    const mod = e.ctrlKey || e.metaKey;
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      if (this.sel.size) {
        this.sel.clear();
        this.selectionChanged();
      } else this.hide();
    } else if (e.key === 'Backspace' || (e.key === 'ArrowUp' && e.altKey)) {
      e.preventDefault();
      this.goUp();
    } else if (e.key === 'Enter') {
      const s = this.selected();
      if (s.length === 1) {
        e.preventDefault();
        this.open(s[0]);
      }
    } else if ((e.key === 'Delete' || (e.key === 'Backspace' && e.metaKey)) && !this.v.viewOnly) {
      e.preventDefault();
      void this.remove();
    } else if (e.key === 'F2' && !this.v.viewOnly) {
      e.preventDefault();
      void this.rename();
    } else if (mod && e.key.toLowerCase() === 'a' && this.cwd) {
      e.preventDefault();
      for (const r of this.visible()) this.sel.add(r.name);
      this.selectionChanged();
    } else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      const vis = this.visible();
      if (!vis.length) return;
      let i = this.anchor;
      i = e.key === 'ArrowDown' ? Math.min(vis.length - 1, i + 1) : Math.max(0, i - 1);
      if (i < 0) i = 0;
      if (!e.shiftKey) this.sel.clear();
      this.sel.add(vis[i].name);
      this.anchor = i;
      this.selectionChanged();
      vis[i].el?.scrollIntoView({ block: 'nearest' });
    }
  }

  private setupDrop(): void {
    let depth = 0;
    const has = (e: DragEvent) => !!e.dataTransfer && Array.from(e.dataTransfer.types).includes('Files');
    this.el.addEventListener('dragenter', (e) => {
      if (!has(e)) return;
      e.preventDefault();
      e.stopPropagation();
      depth++;
      this.el.classList.add('drop');
    });
    this.el.addEventListener('dragover', (e) => {
      if (!has(e)) return;
      e.preventDefault();
      e.stopPropagation();
      if (e.dataTransfer) e.dataTransfer.dropEffect = this.cwd && !this.v.viewOnly ? 'copy' : 'none';
    });
    this.el.addEventListener('dragleave', (e) => {
      if (!has(e)) return;
      e.stopPropagation();
      depth = Math.max(0, depth - 1);
      if (!depth) this.el.classList.remove('drop');
    });
    this.el.addEventListener('drop', (e) => {
      if (!has(e)) return;
      e.preventDefault();
      e.stopPropagation();
      depth = 0;
      this.el.classList.remove('drop');
      const files = Array.from(e.dataTransfer?.files || []);
      if (files.length) this.upload(files);
    });
  }
}

// ── 경로 도우미 ────────────────────────────────────────────

export function join(dir: string, name: string, sep: string): string {
  return dir.endsWith(sep) ? dir + name : dir + sep + name;
}

function trimSep(p: string, sep: string): string {
  // 최상위("C:\", "/")는 그대로
  if (p.length > 1 && p.endsWith(sep) && !/^[A-Za-z]:\\$/.test(p)) return p.slice(0, -1);
  return p;
}

function sameDir(a: string, b: string, sep: string): boolean {
  if (!a || !b) return false;
  const x = trimSep(a, sep);
  const y = trimSep(b, sep);
  // 윈도우·맥은 대소문자를 가리지 않는다
  return x.toLowerCase() === y.toLowerCase();
}

export function baseName(p: string, sep: string): string {
  const t = trimSep(p, sep);
  const i = t.lastIndexOf(sep);
  const b = i >= 0 ? t.slice(i + 1) : t;
  return b.replace(/:$/, '');
}

/** 경로 → 눌러서 이동할 부분들 */
export function crumbs(path: string, sep: string): { label: string; path: string }[] {
  if (!path) return [];
  const out: { label: string; path: string }[] = [];
  if (sep === '\\') {
    let root: string;
    let rest: string;
    if (path.startsWith('\\\\')) {
      const parts = path.slice(2).split('\\');
      root = `\\\\${parts[0] || ''}\\${parts[1] || ''}\\`;
      rest = parts.slice(2).join('\\');
      out.push({ label: `\\\\${parts[0]}\\${parts[1]}`, path: root });
    } else {
      const m = /^([A-Za-z]:)\\?(.*)$/.exec(path);
      if (!m) return [{ label: path, path }];
      root = `${m[1]}\\`;
      rest = m[2];
      out.push({ label: m[1], path: root });
    }
    let cur = root;
    for (const seg of rest.split('\\').filter(Boolean)) {
      cur = join(cur, seg, sep);
      out.push({ label: seg, path: cur });
    }
    return out;
  }
  out.push({ label: '/', path: '/' });
  let cur = '/';
  for (const seg of path.split('/').filter(Boolean)) {
    cur = join(cur, seg, '/');
    out.push({ label: seg, path: cur });
  }
  return out;
}

function uniqueName(base: string, rows: Row[]): string {
  const names = new Set(rows.map((r) => r.name.toLowerCase()));
  if (!names.has(base.toLowerCase())) return base;
  for (let i = 2; i < 1000; i++) {
    const n = `${base} (${i})`;
    if (!names.has(n.toLowerCase())) return n;
  }
  return base;
}

function isImage(name: string): boolean {
  return /\.(png|jpe?g|gif|webp|bmp|heic|tiff?|svg)$/i.test(name);
}

function timeText(ms: number): string {
  const d = new Date(ms);
  const now = new Date();
  const p = (n: number) => String(n).padStart(2, '0');
  const hm = `${p(d.getHours())}:${p(d.getMinutes())}`;
  if (d.toDateString() === now.toDateString()) return `오늘 ${hm}`;
  if (d.getFullYear() === now.getFullYear()) return `${d.getMonth() + 1}/${d.getDate()} ${hm}`;
  return `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
}
