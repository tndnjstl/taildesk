// 확인·입력 대화상자 (Promise). 모달 모양은 dashboard 의 openModal 과 같은 CSS 를 쓴다.
import { h, svg } from '../dom';
import { I } from '../icons';

interface DialogOpts {
  title: string;
  text?: string | HTMLElement;
  ok: string;
  cancel?: string;
  danger?: boolean;
  /** 확인 버튼 옆의 다른 선택 (예: '영구 삭제') — 누르면 'alt' */
  alt?: { label: string; danger?: boolean };
}

function modal(title: string, body: HTMLElement, onClose: () => void): () => void {
  const onKey = (e: KeyboardEvent) => {
    if (e.key === 'Escape') {
      e.stopPropagation();
      e.preventDefault();
      close();
    }
  };
  let closed = false;
  const close = () => {
    if (closed) return;
    closed = true;
    wrap.remove();
    document.removeEventListener('keydown', onKey, true);
    onClose();
  };
  const wrap = h(
    'div.modal-wrap',
    { onclick: (e: Event) => e.target === wrap && close() },
    h(
      'div.modal.dialog',
      { role: 'dialog', 'aria-modal': 'true', 'aria-label': title },
      h('div.modal-head', null, h('h2', null, title), h('button.icon-btn', { type: 'button', 'aria-label': '닫기', onclick: close }, svg(I.x))),
      h('div.modal-body', null, body),
    ),
  );
  // 원격으로 가는 키·포인터 막기
  wrap.addEventListener('pointerdown', (e) => e.stopPropagation());
  document.body.appendChild(wrap);
  document.addEventListener('keydown', onKey, true);
  return close;
}

/** 확인 대화상자: 'ok' | 'alt' | null(취소) */
export function ask(o: DialogOpts): Promise<'ok' | 'alt' | null> {
  return new Promise((resolve) => {
    let result: 'ok' | 'alt' | null = null;
    const okBtn = h(`button.btn.sm${o.danger ? '.danger' : '.primary'}`, { type: 'button' }, o.ok) as HTMLButtonElement;
    const body = h(
      'div.dlg',
      null,
      o.text && (typeof o.text === 'string' ? h('p.dlg-text', null, o.text) : o.text),
      h(
        'div.dlg-actions',
        null,
        h('button.btn.sm.ghost', { type: 'button', onclick: () => close() }, o.cancel || '취소'),
        o.alt &&
          h(
            `button.btn.sm${o.alt.danger ? '.danger-ghost' : '.ghost'}`,
            {
              type: 'button',
              onclick: () => {
                result = 'alt';
                close();
              },
            },
            o.alt.label,
          ),
        okBtn,
      ),
    );
    okBtn.addEventListener('click', () => {
      result = 'ok';
      close();
    });
    const close = modal(o.title, body, () => resolve(result));
    setTimeout(() => okBtn.focus(), 0);
  });
}

/** 한 줄 입력 대화상자: 입력값 또는 null(취소). selectBase 면 확장자 앞까지만 선택 */
export function prompt(title: string, label: string, value: string, ok: string, selectBase = false): Promise<string | null> {
  return new Promise((resolve) => {
    let result: string | null = null;
    const input = h('input.input', { type: 'text', value, spellcheck: false, autocomplete: 'off', 'aria-label': label }) as HTMLInputElement;
    const submit = () => {
      const v = input.value.trim();
      if (!v) {
        input.focus();
        return;
      }
      result = v;
      close();
    };
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter' && !e.isComposing) {
        e.preventDefault();
        submit();
      }
    });
    const body = h(
      'div.dlg',
      null,
      h('label.dlg-label', null, label),
      input,
      h('div.dlg-actions', null, h('button.btn.sm.ghost', { type: 'button', onclick: () => close() }, '취소'), h('button.btn.sm.primary', { type: 'button', onclick: submit }, ok)),
    );
    const close = modal(title, body, () => resolve(result));
    setTimeout(() => {
      input.focus();
      const dot = value.lastIndexOf('.');
      if (selectBase && dot > 0) input.setSelectionRange(0, dot);
      else input.select();
    }, 0);
  });
}
