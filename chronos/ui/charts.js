// Column charts and line charts as SVG, with a tooltip and a table of the same numbers.
import { compact, h } from './lib.js';

const NS = 'http://www.w3.org/2000/svg';
function s(tag, props, ...children) {
  const e = document.createElementNS(NS, tag);
  for (const [k, v] of Object.entries(props)) e.setAttribute(k, v);
  e.append(...children);
  return e;
}
const W = 520, H = 190, L = 44, B = 22, T = 10;

function nice(max, whole) {
  if (!(max > 0)) return whole ? { top: 4, step: 1 } : { top: 1, step: 0.25 };
  const raw = max / 4, p = 10 ** Math.floor(Math.log10(raw));
  let step = [1, 2, 2.5, 5, 10].map((m) => m * p).find((x) => x >= raw);
  if (whole) step = Math.max(1, Math.ceil(step));
  return { top: Math.ceil(max / step) * step, step };
}
/** A column with a rounded top and a square foot. */
const column = (x, y, w, height, r) => {
  const q = Math.min(r, height, w / 2);
  return `M${x},${y + height}v${-(height - q)}q0,${-q} ${q},${-q}h${w - 2 * q}q${q},0 ${q},${q}v${height - q}z`;
};

/** `series` is [{ name, color, values }] over `labels`. `kind` is "columns" (stacked) or "lines". */
export function chart({ title, sub, labels, series, kind = 'columns', format = compact, whole = true }) {
  const n = labels.length;
  const sums = labels.map((_, i) => series.reduce((a, x) => a + (x.values[i] || 0), 0));
  const max = kind === 'columns' ? Math.max(...sums) : Math.max(...series.flatMap((x) => x.values.map((v) => v || 0)));
  const { top, step } = nice(max, whole);
  const y = (v) => T + (H - T - B) * (1 - v / top);
  const band = (W - L) / n, mid = (i) => L + band * (i + 0.5);
  const svg = s('svg', { viewBox: `0 0 ${W} ${H}`, role: 'img', 'aria-label': `${title}. The table below has every value.` });
  for (let v = 0; v <= top + step / 2; v += step) {
    svg.append(s('line', { x1: L, x2: W, y1: y(v), y2: y(v), stroke: v ? 'var(--grid)' : 'var(--strong)', 'stroke-width': 1 }), s('text', { x: L - 7, y: y(v) + 4, 'text-anchor': 'end' }, format(v)));
  }
  const every = Math.ceil(n / 6);
  labels.forEach((l, i) => { if ((n - 1 - i) % every === 0) svg.append(s('text', { x: mid(i), y: H - 5, 'text-anchor': i === n - 1 && n > 6 ? 'end' : 'middle', ...(i === n - 1 && n > 6 ? { x: W } : {}) }, l)); });
  const guide = s('line', { y1: T, y2: H - B, stroke: 'var(--strong)', 'stroke-width': 1, visibility: 'hidden' });
  svg.append(guide);
  if (kind === 'columns') {
    const w = Math.min(24, band * 0.7);
    labels.forEach((_, i) => {
      const shown = series.filter((x) => x.values[i] > 0);
      let base = 0;
      shown.forEach((x, k) => {
        const last = k === shown.length - 1, y1 = y(base + x.values[i]), y0 = y(base) - (k ? 2 : 0), height = Math.max(1, y0 - y1);
        svg.append(s('path', { d: column(mid(i) - w / 2, y1, w, height, last ? 4 : 0), fill: x.color }));
        base += x.values[i];
      });
    });
  } else {
    for (const x of series) {
      let d = '', pen = false;
      x.values.forEach((v, i) => { if (v == null) pen = false; else { d += `${pen ? 'L' : 'M'}${mid(i)},${y(v)}`; pen = true; } });
      svg.append(s('path', { d, fill: 'none', stroke: x.color, 'stroke-width': 2, 'stroke-linejoin': 'round', 'stroke-linecap': 'round' }));
      // A day with no neighbours has no line, so it gets a dot, as does the latest one.
      x.values.forEach((v, i) => {
        const alone = x.values[i - 1] == null && x.values[i + 1] == null, latest = x.values.slice(i + 1).every((z) => z == null);
        if (v != null && (alone || latest)) svg.append(s('circle', { cx: mid(i), cy: y(v), r: 4, fill: x.color, stroke: 'var(--surface)', 'stroke-width': 2 }));
      });
    }
  }
  const tip = h('div.tip', { hidden: true });
  const plot = h('div.plot', {}, svg, tip);
  const hide = () => { tip.hidden = true; guide.setAttribute('visibility', 'hidden'); };
  const show = (i) => {
    tip.replaceChildren(h('b', { style: 'padding:0' }, labels[i]), ...series.map((x) => h('div', {}, h('i', { style: `background:${x.color}` }), x.name, h('b.num', {}, x.values[i] == null ? '–' : format(x.values[i])))));
    tip.hidden = false;
    const px = (mid(i) / W) * plot.clientWidth, right = px > plot.clientWidth / 2;
    tip.style.left = right ? '' : `${px + 12}px`;
    tip.style.right = right ? `${plot.clientWidth - px + 12}px` : '';
    guide.setAttribute('x1', mid(i)); guide.setAttribute('x2', mid(i)); guide.setAttribute('visibility', 'visible');
  };
  svg.addEventListener('pointermove', (e) => {
    const b = svg.getBoundingClientRect(), i = Math.floor((((e.clientX - b.left) / b.width) * W - L) / band);
    if (i >= 0 && i < n) show(i); else hide();
  });
  svg.addEventListener('pointerleave', hide);
  const rows = labels.map((l, i) => [l, series.map((x) => x.values[i])]).filter(([, v]) => v.some((z) => z)).reverse();
  return h('figure.box', {}, h('figcaption', {}, title, sub && h('div.sub', {}, sub)),
    series.length > 1 && h('div.legend', {}, series.map((x) => h('span', {}, h('i', { style: `background:${x.color}` }), x.name))),
    plot,
    h('details', {}, h('summary.small.muted', { style: 'cursor:pointer' }, 'Show as table'),
      rows.length ? h('div.scroll', {}, h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Day'), series.map((x) => h('th.n', {}, x.name)))), h('tbody', {}, rows.map(([l, v]) => h('tr', {}, h('td', {}, l), v.map((z) => h('td.n', {}, z == null ? '–' : format(z)))))))) : h('p.muted.small', {}, 'No activity in this period.')));
}
