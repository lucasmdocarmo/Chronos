// Small helpers shared by every page. Text always enters the page as text, never as HTML.

export function h(tag, props, ...children) {
  const [name, ...classes] = tag.split('.');
  const e = document.createElement(name || 'div');
  if (classes.length) e.className = classes.join(' ');
  for (const [k, v] of Object.entries(props || {})) {
    if (v == null || v === false) continue;
    if (k.startsWith('on')) e.addEventListener(k.slice(2), v);
    else if (k === 'class') e.className = [e.className, v].filter(Boolean).join(' ');
    else if (['value', 'checked', 'disabled', 'open', 'selected', 'required', 'hidden'].includes(k)) e[k] = v;
    else e.setAttribute(k, v === true ? '' : v);
  }
  e.append(...children.flat(9).filter((c) => c != null && c !== false));
  return e;
}

export class ApiError extends Error {
  constructor(status, message) { super(message); this.status = status; }
}

const keyName = 'chronos.key';
export const getKey = () => localStorage.getItem(keyName) || '';
export const setKey = (k) => (k ? localStorage.setItem(keyName, k) : localStorage.removeItem(keyName));
let asking = null;

async function send(method, path, body) {
  const headers = {};
  if (getKey()) headers.authorization = `Bearer ${getKey()}`;
  let data = body;
  if (body !== undefined && !(body instanceof FormData)) {
    headers['content-type'] = 'application/json';
    data = JSON.stringify(body);
  }
  let r;
  try {
    r = await fetch(path, { method, headers, body: data });
  } catch {
    throw new ApiError(0, 'Chronos is not answering. Check that it is still running in your terminal.');
  }
  if (r.status === 401) {
    asking ??= askKey().finally(() => { asking = null; });
    await asking;
    return send(method, path, body);
  }
  if (!r.ok) {
    let text = `The request failed (${r.status}).`;
    try {
      const d = (await r.json()).detail;
      if (typeof d === 'string') text = d;
      else if (Array.isArray(d)) text = d.map((x) => `${(x.loc || []).at(-1) ?? ''}: ${x.msg}`).join('. ');
      else if (d?.message) text = d.message;
    } catch { /* not JSON */ }
    throw new ApiError(r.status, text);
  }
  return r;
}

export async function api(method, path, body) {
  const r = await send(method, path, body);
  return r.status === 204 ? null : r.json();
}
export const get = (path) => api('GET', path);
export const post = (path, body = {}) => api('POST', path, body);

/** Posts a form and calls `each` for every server-sent event. */
export async function stream(path, fields, each) {
  const f = new FormData();
  for (const [k, v] of Object.entries(fields)) if (v != null) f.append(k, v);
  const r = await send('POST', path, f);
  const reader = r.body.pipeThrough(new TextDecoderStream()).getReader();
  let rest = '';
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    rest += value;
    const lines = rest.split('\n');
    rest = lines.pop();
    for (const l of lines) if (l.startsWith('data:')) each(JSON.parse(l.slice(5)));
  }
}

export function toast(text) {
  const t = h('div', {}, text);
  document.getElementById('toasts').append(t);
  setTimeout(() => t.remove(), 5000);
}

/** Runs an action from a button: blocks double clicks and reports failure. */
export const act = (fn) => async (e) => {
  e?.preventDefault?.();
  const b = e?.submitter || e?.currentTarget;
  if (b?.disabled) return;
  if (b && 'disabled' in b) b.disabled = true;
  try { await fn(e); } catch (x) { toast(x.message); } finally { if (b && 'disabled' in b) b.disabled = false; }
};

/** A modal form. Resolves to the button's value, or null when dismissed. `save` may throw to keep it open. */
export function dialog(title, body, { ok = 'Save', danger = false, save = null, cancel = 'Cancel', extra = null } = {}) {
  return new Promise((resolve) => {
    const error = h('p.fail', { role: 'alert', hidden: true });
    let result = null;
    const okButton = ok && h(danger ? 'button.danger' : 'button.primary', { type: 'submit' }, ok);
    const d = h('dialog', { 'aria-label': title },
      h('form', {
        onsubmit: async (e) => {
          e.preventDefault();
          if (okButton) okButton.disabled = true;
          try { result = save ? ((await save()) ?? true) : true; d.close(); } catch (x) { error.textContent = x.message; error.hidden = false; }
          if (okButton) okButton.disabled = false;
        },
      }, h('h2', {}, title), body, error, h('div.end', {}, extra, h('button', { type: 'button', onclick: () => d.close() }, cancel), okButton)));
    d.addEventListener('close', () => { d.remove(); resolve(result); });
    document.body.append(d);
    d.showModal();
  });
}
export const confirm = (title, text, ok = 'Delete') => dialog(title, h('p', {}, text), { ok, danger: true });

async function askKey() {
  const input = h('input', { type: 'password', autocomplete: 'current-password', required: true });
  const done = await dialog('Enter the key', h('div.body', {}, h('p.muted', {}, 'This Chronos is protected. The key is the CHRONOS_KEY value it was started with. It is kept in this browser.'), h('label.field', {}, 'Key', input)), { ok: 'Continue', save: () => setKey(input.value.trim()) });
  if (!done) throw new ApiError(401, 'A key is needed to use this Chronos.');
}

// ---- values as text ----------------------------------------------------------------------------

export const toDate = (v) => new Date(typeof v === 'number' ? v * 1000 : v);
export function ago(v) {
  if (!v) return '';
  const s = (Date.now() - toDate(v)) / 1000;
  const f = new Intl.RelativeTimeFormat(undefined, { numeric: 'auto' });
  const a = Math.abs(s);
  if (a < 45) return s < 0 ? 'in a moment' : 'just now';
  for (const [unit, n, max] of [['minute', 60, 3600], ['hour', 3600, 86400], ['day', 86400, 7 * 86400]]) if (a < max) return f.format(-Math.round(s / n), unit);
  return toDate(v).toLocaleDateString(undefined, { day: 'numeric', month: 'short', year: 'numeric' });
}
export const when = (v) => (v ? toDate(v).toLocaleString(undefined, { dateStyle: 'medium', timeStyle: 'short' }) : '');
export const time = (v) => h('time', { title: when(v), datetime: v ? toDate(v).toISOString() : null, class: 'muted small nowrap' }, ago(v));
export const compact = (n) => (n == null ? '–' : new Intl.NumberFormat(undefined, n >= 10000 ? { notation: 'compact', maximumFractionDigits: 1 } : { maximumFractionDigits: 1 }).format(n));
export const secs = (s) => (s == null ? '–' : s < 1 ? `${Math.round(s * 1000)} ms` : s < 90 ? `${s.toFixed(1)} s` : `${Math.floor(s / 60)} min ${Math.round(s % 60)} s`);
export const plural = (n, one, many = `${one}s`) => `${compact(n)} ${n === 1 ? one : many}`;

const STATES = {
  COMPLETED: ['good', '✓', 'Finished'], OK: ['good', '✓', 'OK'], PASSED: ['good', '✓', 'Passed'], approved: ['good', '✓', 'Approved'], success: ['good', '✓', 'Finished'], done: ['good', '✓', 'Done'],
  RUNNING: ['', '●', 'Running'], PENDING: ['', '○', 'Starting'], running: ['', '●', 'Running'],
  PAUSED: ['warn', '!', 'Needs approval'], paused: ['warn', '!', 'Needs approval'], pending: ['warn', '!', 'Waiting for you'],
  ERROR: ['bad', '×', 'Failed'], FAILED: ['bad', '×', 'Failed'], failed: ['bad', '×', 'Failed'], rejected: ['bad', '×', 'Rejected'],
  CANCELLED: ['', '–', 'Stopped'], cancelled: ['', '–', 'Cancelled'],
};
export function state(s, label) {
  const [cls, mark, text] = STATES[s] || ['', '●', String(s ?? '')];
  return h('span.state', { class: cls }, h('i', { 'aria-hidden': 'true' }, mark), label || text);
}

// ---- page parts --------------------------------------------------------------------------------

export const head = (title, about, ...actions) => h('div.head', {}, h('div', {}, h('h1', {}, title), about && h('p', {}, about)), actions.length ? h('div.row', {}, actions) : null);
export const empty = (text, ...actions) => h('div.empty', {}, h('p', {}, text), actions.length ? h('div.row', {}, actions) : null);
export const field = (label, input, hint) => h('label.field', {}, label, input, hint && h('small', {}, hint));
export const check = (label, input, hint) => h('label.check', {}, input, h('span', {}, label, hint && h('small', {}, hint)));
export const select = (options, value, props) => h('select', props, options.map(([v, t]) => h('option', { value: v, selected: v === value }, t ?? v)));

/** A list that loads page by page. `row` builds one entry. */
export async function paged(path, row, none) {
  const wrap = h('div.stack', {});
  const list = h('div.list', {});
  const join = path.includes('?') ? '&' : '?';
  let page = 0;
  const more = h('button', { onclick: act(load) }, 'Show more');
  async function load() {
    const r = await get(`${path}${join}page=${++page}&limit=30`);
    list.append(...r.data.map(row));
    more.hidden = page >= r.meta.total_pages;
    if (!r.meta.total_count) wrap.replaceChildren(none);
  }
  wrap.append(list, h('div', {}, more));
  await load();
  return wrap;
}

// ---- Markdown ----------------------------------------------------------------------------------

const INLINE = /(`+)([\s\S]+?)\1|\*\*([\s\S]+?)\*\*|(?<![\w*])[*_](?![\s*_])([^*_\n]+?)[*_](?!\w)|\[([^\]\n]+)\]\(([^\s)]+)\)|(https?:\/\/[^\s<>()]+[^\s<>().,;:!?'"])/g;
function inline(text) {
  const out = [];
  let at = 0;
  for (const m of text.matchAll(INLINE)) {
    if (m.index > at) out.push(text.slice(at, m.index));
    at = m.index + m[0].length;
    if (m[2] != null) out.push(h('code', {}, m[2]));
    else if (m[3] != null) out.push(h('strong', {}, inline(m[3])));
    else if (m[4] != null) out.push(h('em', {}, inline(m[4])));
    else {
      const url = m[6] ?? m[7];
      out.push(/^(https?:|mailto:)/i.test(url) ? h('a', { href: url, target: '_blank', rel: 'noopener noreferrer' }, m[5] ?? url) : m[0]);
    }
  }
  if (at < text.length) out.push(text.slice(at));
  return out;
}

const ITEM = /^(\s*)([-*+]|\d+[.)])\s+(.*)$/;
export function markdown(text) {
  const root = h('div.md', {});
  const lines = String(text ?? '').replace(/\r/g, '').split('\n');
  let i = 0;
  const special = (l) => /^\s*(```|#{1,6}\s|>|\|)/.test(l) || ITEM.test(l) || /^\s*([-*_])(\s*\1){2,}\s*$/.test(l);
  while (i < lines.length) {
    const l = lines[i];
    if (!l.trim()) { i++; continue; }
    if (/^\s*```/.test(l)) {
      const code = [];
      while (++i < lines.length && !/^\s*```\s*$/.test(lines[i])) code.push(lines[i]);
      i++;
      root.append(h('pre', {}, h('code', {}, code.join('\n'))));
    } else if (/^#{1,6}\s/.test(l)) {
      root.append(h(l.startsWith('# ') ? 'h3' : 'h4', {}, inline(l.replace(/^#+\s+/, '').replace(/\s#+$/, ''))));
      i++;
    } else if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(l)) {
      root.append(h('hr', {})); i++;
    } else if (/^\s*>/.test(l)) {
      const q = [];
      while (i < lines.length && /^\s*>/.test(lines[i])) q.push(lines[i++].replace(/^\s*>\s?/, ''));
      root.append(h('blockquote', {}, ...markdown(q.join('\n')).childNodes));
    } else if (/^\s*\|/.test(l) && /^\s*\|?[\s:|-]+$/.test(lines[i + 1] ?? '') && lines[i + 1].includes('-')) {
      const cells = (s) => s.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
      const top = cells(l);
      i += 2;
      const rows = [];
      while (i < lines.length && /^\s*\|/.test(lines[i])) rows.push(cells(lines[i++]));
      root.append(h('div.scroll', {}, h('table', {}, h('thead', {}, h('tr', {}, top.map((c) => h('th', {}, inline(c))))), h('tbody', {}, rows.map((r) => h('tr', {}, r.map((c) => h('td', {}, inline(c)))))))));
    } else if (ITEM.test(l)) {
      root.append(list());
    } else {
      const p = [l]; i++;
      while (i < lines.length && lines[i].trim() && !special(lines[i])) p.push(lines[i++]);
      root.append(h('p', {}, p.flatMap((x, n) => (n ? [h('br', {}), ...inline(x)] : inline(x)))));
    }
  }
  function list() {
    const [, pad, mark] = lines[i].match(ITEM);
    const ordered = /\d/.test(mark);
    const box = h(ordered ? 'ol' : 'ul', ordered ? { start: parseInt(mark, 10) } : {});
    while (i < lines.length) {
      const m = lines[i].match(ITEM);
      if (m && m[1].length > pad.length + 1 && box.lastChild) { box.lastChild.append(list()); continue; }
      if (m && m[1].length + 1 >= pad.length && /\d/.test(m[2]) === ordered) { box.append(h('li', {}, inline(m[3]))); i++; continue; }
      if (!m && lines[i].trim() && /^\s{2,}/.test(lines[i]) && box.lastChild) { box.lastChild.append(' ', ...inline(lines[i].trim())); i++; continue; }
      // A blank line between two items of the same list.
      if (!lines[i].trim() && ITEM.test(lines[i + 1] ?? '') && lines[i + 1].match(ITEM)[1].length >= pad.length && /\d/.test(lines[i + 1].match(ITEM)[2]) === ordered) { i++; continue; }
      break;
    }
    return box;
  }
  return root;
}
