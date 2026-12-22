// Pages about stored data and activity: knowledge, memory, schedules, traces, evaluations, metrics, settings.
import { act, ago, api, compact, confirm, dialog, empty, field, get, getKey, h, head, paged, plural, post, secs, select, setKey, state, time, toast, when } from './lib.js';
import { chart } from './charts.js';
import { go, route } from './app.js';

const people = async (kinds = ['agent', 'team', 'workflow']) => (await Promise.all(kinds.map(async (k) => (await get(`/${k}s`)).map((c) => [`${k}/${c.id}`, k === 'agent' ? c.name : `${c.name} (${k})`])))).flat();

// ---- knowledge ---------------------------------------------------------------------------------

export async function knowledge() {
  const add = act(async () => {
    const name = h('input', {}), file = h('input', { type: 'file', accept: '.txt,.md,.markdown,.csv,.json,.html,.htm,.xml,.yaml,.yml,.log,.rs,.py,.js,.ts,text/*' }), url = h('input', { type: 'url', placeholder: 'https://' }), text = h('textarea', { rows: 6 });
    const boxes = { file: field('File', file, 'Text files: txt, md, csv, json, html and code.'), url: field('Address', url), text: field('Text', text) };
    const from = select([['file', 'A file'], ['url', 'A web page'], ['text', 'Text I paste']], 'file', { onchange: show });
    function show() { for (const k in boxes) boxes[k].hidden = k !== from.value; }
    show();
    const saved = await dialog('Add to knowledge', h('div.body', {}, field('Add from', from), boxes.file, boxes.url, boxes.text, field('Name (optional)', name)), { ok: 'Add', save: () => {
      const f = new FormData();
      if (name.value.trim()) f.append('name', name.value.trim());
      if (from.value === 'file') { if (!file.files[0]) throw new Error('Choose a file.'); f.append('file', file.files[0]); }
      if (from.value === 'url') { if (!url.value) throw new Error('Enter an address.'); f.append('url', url.value); }
      if (from.value === 'text') { if (!text.value.trim()) throw new Error('Paste some text.'); f.append('text_content', text.value); }
      return api('POST', '/knowledge/content', f);
    } });
    if (saved) route();
  });
  const query = h('input', { type: 'search', placeholder: 'Try a search as an agent would', 'aria-label': 'Search knowledge' }), hits = h('div.stack', {});
  const list = await paged('/knowledge/content', (c) => {
    const row = h('div', {}, h('div.grow', {}, h('b', {}, c.name), h('div.muted.small', {}, [c.description, c.size && `${compact(c.size / 1024)} KB`].filter(Boolean).join(', '))), time(c.created_at),
      h('button.slim.danger', { onclick: act(async () => { if (await confirm(`Delete ${c.name}?`, 'Agents will no longer find it.')) { await api('DELETE', `/knowledge/content/${c.id}`); route(); } }) }, 'Delete'));
    return row;
  }, empty('Add documents here, then turn on “Search the knowledge base” for an agent.', h('button.primary', { onclick: add }, 'Add a document')));
  return [head('Knowledge', 'Documents that agents can search by keyword.', h('button.primary', { onclick: add }, 'Add')), list,
    h('section', {}, h('h2', {}, 'Test a search'), h('form.row', { onsubmit: act(async (e) => {
      e.preventDefault();
      if (!query.value.trim()) return;
      const r = await post('/knowledge/search', { query: query.value, max_results: 5 });
      hits.replaceChildren(...(r.data.length ? r.data.map((x) => h('div.box', {}, h('b', {}, x.name), h('p.small', { style: 'white-space:pre-wrap;margin-top:4px' }, x.content))) : [h('p.muted', {}, 'Nothing found.')]));
    }) }, h('div.grow', {}, query), h('button', {}, 'Search')), hits)];
}

// ---- memory ------------------------------------------------------------------------------------

export async function memory() {
  const edit = (m) => act(async () => {
    const text = h('textarea', { value: m?.memory || '', required: true }), topics = h('input', { value: (m?.topics || []).join(', ') });
    const body = () => ({ memory: text.value, topics: topics.value.split(',').map((t) => t.trim()).filter(Boolean) });
    if (await dialog(m ? 'Edit memory' : 'Add memory', h('div.body', {}, field('Fact', text), field('Topics', topics, 'Separate them with commas.')), { save: () => (m ? api('PATCH', `/memories/${m.memory_id}`, body()) : post('/memories', body())) })) route();
  });
  const list = await paged('/memories', (m) => h('div', {}, h('div.grow', {}, m.memory, h('div.muted.small', {}, [m.user_id !== 'default' && m.user_id, ...(m.topics || [])].filter(Boolean).join(', '))), time(m.updated_at), h('button.slim', { onclick: edit(m) }, 'Edit'),
    h('button.slim.danger', { onclick: act(async () => { if (await confirm('Delete this memory?', m.memory)) { await api('DELETE', `/memories/${m.memory_id}`); route(); } }) }, 'Delete')), empty('Agents with memory turned on save what they learn about you here.', h('button', { onclick: edit(null) }, 'Add one yourself')));
  return [head('Memory', 'Facts that agents remember about you between sessions.', h('button', { onclick: edit(null) }, 'Add')), list];
}

// ---- schedules ---------------------------------------------------------------------------------

const REPEAT = [['0 * * * *', 'Every hour'], ['0 9 * * *', 'Every day at 9:00'], ['0 9 * * 1-5', 'Weekdays at 9:00'], ['0 9 * * 1', 'Mondays at 9:00'], ['0 9 1 * *', 'The 1st of each month at 9:00'], ['', 'Custom']];
export async function schedules() {
  const who = await people();
  const edit = (s) => act(async () => {
    const [, k, id] = s?.endpoint.match(/^\/(\w+)s\/([^/]+)\/runs/) || [];
    const name = h('input', { value: s?.name || '', required: true }), target = select(who, s ? `${k}/${decodeURIComponent(id)}` : who[0]?.[0]), message = h('textarea', { value: s?.payload?.message || '', required: true });
    const cron = h('input', { value: s?.cron || REPEAT[1][0], required: true }), known = REPEAT.some((r) => r[0] === cron.value);
    const cronBox = field('Cron expression', cron, 'Minute, hour, day of month, month, day of week.'); cronBox.hidden = known;
    const repeat = select(REPEAT, known ? cron.value : '', { onchange: () => { cronBox.hidden = !!repeat.value; if (repeat.value) cron.value = repeat.value; } });
    const zones = Intl.supportedValuesOf?.('timeZone') || [], here = Intl.DateTimeFormat().resolvedOptions().timeZone, zone = select([...new Set([s?.timezone || here, 'UTC', ...zones])].map((z) => [z]), s?.timezone || here);
    const body = () => { const [kind, to] = target.value.split('/'); return { name: name.value, cron_expr: cron.value, timezone: zone.value, endpoint: `/${kind}s/${encodeURIComponent(to)}/runs`, method: 'POST', payload: { ...s?.payload, message: message.value } }; };
    if (await dialog(s ? 'Edit schedule' : 'New schedule', h('div.body', {}, field('Name', name), field('Who runs', target), field('Message', message), h('div.two', {}, field('Repeats', repeat), field('Time zone', zone)), cronBox), { save: () => (s ? api('PATCH', `/schedules/${s.id}`, body()) : post('/schedules', body())) })) route();
  });
  if (!who.length) return [head('Schedules'), empty('Create an agent first, then schedule it.', h('a.button.primary', { href: '#/edit/agent' }, 'Create an agent'))];
  const label = (s) => REPEAT.find((r) => r[0] === s.cron)?.[1] || s.cron;
  const list = await paged('/schedules', (s) => h('div', {}, h('div.grow', {}, h('b', {}, s.name), h('div.muted.small', {}, `${label(s)} (${s.timezone})`, s.enabled ? `, next ${ago(s.next_run_at)}` : ', off')),
    h('button.slim', { onclick: act(async () => { await post(`/schedules/${s.id}/trigger`); toast('Started. It appears in Sessions.'); }) }, 'Run now'),
    h('button.slim', { onclick: act(async () => { await post(`/schedules/${s.id}/${s.enabled ? 'disable' : 'enable'}`); route(); }) }, s.enabled ? 'Turn off' : 'Turn on'),
    h('button.slim', { onclick: act(async () => {
      const { data } = await get(`/schedules/${s.id}/runs?limit=20`);
      await dialog(`Runs of ${s.name}`, data.length ? h('div.list', {}, data.map((r) => h('div', {}, state(r.status), h('span.grow.fail.small', {}, r.error || ''), time(r.triggered_at || r.created_at)))) : h('p.muted', {}, 'It has not run yet.'), { ok: null, cancel: 'Close' });
    }) }, 'Runs'), h('button.slim', { onclick: edit(s) }, 'Edit'),
    h('button.slim.danger', { onclick: act(async () => { if (await confirm(`Delete ${s.name}?`, 'It will not run again.')) { await api('DELETE', `/schedules/${s.id}`); route(); } }) }, 'Delete')), empty('Send a message to an agent, a team or a workflow at set times.', h('button.primary', { onclick: edit(null) }, 'Create a schedule')));
  return [head('Schedules', 'These run only while Chronos is running.', h('button.primary', { onclick: edit(null) }, 'New schedule')), list];
}

// ---- traces ------------------------------------------------------------------------------------

export async function traces() {
  return [head('Traces', 'What happened inside each run, step by step.'), await paged('/traces', (t) => h('div', {}, h('div.grow', {}, h('a.main', { href: `#/trace/${t.trace_id}` }, t.name.replace(/\.run$/, '')), h('div.muted.small', {}, (t.input || '').slice(0, 140))), state(t.status), h('span.tag.num', {}, `${plural(t.total_spans, 'step')}, ${t.duration}`), time(t.start_time)), empty('Runs leave a trace here.', h('a.button', { href: '#/chat' }, 'Start a chat')))];
}
export async function trace([id]) {
  const t = await get(`/traces/${encodeURIComponent(id)}`);
  const start = +new Date(t.start_time), whole = Math.max(1, new Date(t.end_time) - start);
  const list = h('div.list', {});
  const walk = (s, depth) => {
    const from = ((new Date(s.start_time) - start) / whole) * 100, width = ((new Date(s.end_time || t.end_time) - new Date(s.start_time)) / whole) * 100, bad = s.status === 'ERROR';
    const detail = h('div', { hidden: true }, h('div.stack.grow', {}, s.error && h('p.fail', {}, s.error), s.metadata && Object.keys(s.metadata).length > 0 && h('p.muted.small', {}, Object.entries(s.metadata).filter(([, v]) => v != null).map(([k, v]) => `${k.replaceAll('_', ' ')}: ${typeof v === 'object' ? JSON.stringify(v) : v}`).join(', ')), s.input && [h('b.small', {}, 'Input'), h('pre', {}, s.input)], s.output && [h('b.small', {}, 'Output'), h('pre', {}, s.output)]));
    const b = h('button.span', { 'aria-expanded': 'false', onclick: () => { detail.hidden = !detail.hidden; b.setAttribute('aria-expanded', !detail.hidden); } },
      h('span', { style: `padding-left:${depth * 16}px;overflow-wrap:anywhere` }, bad && state('ERROR', ''), bad && ' ', s.name.replace(/\.(run|invoke)$/, ''), h('span.muted.small', {}, ` ${s.type.toLowerCase().replace('llm', 'model')}`)),
      h('span.track', {}, h('i', { class: bad ? 'bad' : '', style: `left:${Math.min(from, 99)}%;width:${Math.min(width, 100 - Math.min(from, 99))}%` })), h('span.muted.small.num', { style: 'text-align:right' }, s.duration));
    list.append(b, detail);
    (s.spans || []).forEach((c) => walk(c, depth + 1));
  };
  t.tree.forEach((s) => walk(s, 0));
  return [head(t.name.replace(/\.run$/, ''), `${when(t.start_time)}, ${t.duration}`, state(t.status), h('a.button', { href: '#/traces' }, 'All traces')), list];
}

// ---- evaluations -------------------------------------------------------------------------------

const TYPES = [['accuracy', 'Accuracy: compare with an expected answer'], ['agent_as_judge', 'Judge: grade against your criteria'], ['reliability', 'Reliability: check that tools are used'], ['performance', 'Performance: measure the time taken']];
const typeName = (t) => TYPES.find((x) => x[0] === t)?.[1].split(':')[0] || t;
function outcome(e) {
  const d = e.eval_data;
  if (e.eval_type === 'performance') return h('span.num', {}, `${secs(d.avg_run_time)} on average`);
  if (e.eval_type === 'reliability') return state(d.eval_status);
  return h('span.num', {}, `${compact(d.avg_score)} of 10`);
}
export async function evals() {
  const who = await people(['agent', 'team']);
  const create = act(async () => {
    const name = h('input', {}), target = select(who), type = select(TYPES, 'accuracy', { onchange: show }), input = h('textarea', { required: true, rows: 2 }), expected = h('textarea', { rows: 2 }), criteria = h('textarea', { rows: 2 }), calls = h('input', { placeholder: 'multiply, read_page' }), rounds = h('input', { type: 'number', min: 1, max: 20, value: 1 });
    const boxes = { accuracy: field('Expected answer', expected), agent_as_judge: field('Criteria', criteria), reliability: field('Tools it should use', calls, 'Separate them with commas.') };
    function show() { for (const k in boxes) boxes[k].hidden = k !== type.value; }
    show();
    const r = await dialog('New evaluation', h('div.body', {}, h('div.two', {}, field('Who to test', target), field('Kind', type)), field('Message to send', input), Object.values(boxes), h('div.two', {}, field('Repeat', rounds), field('Name (optional)', name)), h('p.muted.small', {}, 'This runs the agent now and can take a while.')), { ok: 'Run', save: () => {
      const [kind, id] = target.value.split('/');
      return post('/eval-runs', { [`${kind}_id`]: id, eval_type: type.value, input: input.value, num_iterations: +rounds.value, name: name.value || input.value.slice(0, 60), expected_output: expected.value || undefined, criteria: criteria.value || undefined, expected_tool_calls: calls.value.split(',').map((x) => x.trim()).filter(Boolean) });
    } });
    if (r) route();
  });
  const open = (e) => act(async () => {
    const d = e.eval_data;
    const part = (label, text) => text && [h('b.small', {}, label), h('pre', {}, text)];
    await dialog(e.name || typeName(e.eval_type), h('div.body', {}, h('p.muted', {}, `${typeName(e.eval_type)}, ${e.evaluated_component_name}, ${e.model_id}`), part('Message', e.eval_input.input),
      (d.results || []).map((r) => h('div.stack', {}, h('b', {}, `${compact(r.score)} of 10`), h('p', {}, r.reason), part('Answer', r.output))),
      e.eval_type === 'reliability' && h('div', {}, [['Used', d.passed_tool_calls], ['Failed', d.failed_tool_calls], ['Missing', d.missing_tool_calls], ['Not expected', d.additional_tool_calls]].filter((x) => x[1]?.length).map(([l, v]) => h('p', {}, `${l}: ${v.join(', ')}`))),
      e.eval_type === 'performance' && h('p.num', {}, `Fastest ${secs(d.min_run_time)}, median ${secs(d.median_run_time)}, slowest ${secs(d.max_run_time)} over ${plural(d.run_times.length, 'run')}.`)), { ok: null, cancel: 'Close' });
  });
  const list = await paged('/eval-runs', (e) => h('div', {}, h('div.grow', {}, h('b', {}, e.name || typeName(e.eval_type)), h('div.muted.small', {}, `${typeName(e.eval_type)}, ${e.evaluated_component_name}`)), outcome(e), time(e.created_at), h('button.slim', { onclick: open(e) }, 'Details'),
    h('button.slim.danger', { onclick: act(async () => { await api('DELETE', '/eval-runs', { eval_run_ids: [e.id] }); route(); }) }, 'Delete')), empty('Test an agent the same way each time you change it.', who.length > 0 && h('button.primary', { onclick: create }, 'Run an evaluation')));
  return [head('Evaluations', 'Checks of how well agents and teams answer.', who.length > 0 && h('button.primary', { onclick: create }, 'New evaluation')), list];
}

// ---- metrics -----------------------------------------------------------------------------------

export async function metrics([days = '30']) {
  const n = [7, 30, 90].includes(+days) ? +days : 30;
  const q = `?starting_date=${new Date(Date.now() - (n - 1) * 864e5).toISOString().slice(0, 10)}`;
  const [runs, tokens, latency, models] = await Promise.all(['runs', 'tokens', 'latency', 'models'].map((m) => get(`/os/metrics/${m}${q}`)));
  const day = (m) => new Date(m.date).toLocaleDateString(undefined, { day: 'numeric', month: 'short', timeZone: 'UTC' });
  const col = (list, key, scale = 1) => list.map((m) => (m[key] == null ? null : m[key] * scale));
  const change = (v) => (v == null ? '' : `${v > 0 ? '+' : ''}${v}% from the ${n} days before`);
  const failed = runs.metrics.reduce((a, m) => a + m.failed_runs_count, 0);
  const tile = (label, value, sub) => h('div.tile', {}, h('span.muted.small', {}, label), h('b', {}, value), h('span.muted.small', {}, sub || ' '));
  return [head('Metrics', null, select([['7', 'Last 7 days'], ['30', 'Last 30 days'], ['90', 'Last 90 days']], String(n), { 'aria-label': 'Period', style: 'width:auto', onchange: (e) => go(`#/metrics/${e.target.value}`) })),
    h('div.stack', {}, h('div.tiles', {}, tile('Runs', compact(runs.total_runs), change(runs.change_percent)), tile('Failed runs', compact(failed), runs.total_runs ? `${compact((failed / runs.total_runs) * 100)}% of runs` : ''), tile('Tokens', compact(tokens.total_tokens), change(tokens.change_percent)), tile('Typical run time', latency.median_duration_ms == null ? '–' : secs(latency.median_duration_ms / 1000), 'Median')),
      h('div.charts', {},
        chart({ title: 'Runs per day', labels: runs.metrics.map(day), series: [{ name: 'Agents', color: 'var(--s1)', values: col(runs.metrics, 'agent_runs_count') }, { name: 'Teams', color: 'var(--s2)', values: col(runs.metrics, 'team_runs_count') }, { name: 'Workflows', color: 'var(--s3)', values: col(runs.metrics, 'workflow_runs_count') }] }),
        chart({ title: 'Tokens per day', labels: tokens.metrics.map(day), series: [{ name: 'Tokens', color: 'var(--s1)', values: col(tokens.metrics, 'tokens_count') }] }),
        chart({ title: 'Run time', sub: 'Half of the runs finish within the median, and 95 of 100 within the slow line.', kind: 'lines', whole: false, format: secs, labels: latency.metrics.map(day), series: [{ name: 'Median', color: 'var(--s1)', values: col(latency.metrics, 'median_duration_ms', 0.001) }, { name: 'Slow (95 of 100)', color: 'var(--s2)', values: col(latency.metrics, 'p95_duration_ms', 0.001) }] }),
        h('figure.box', {}, h('figcaption', {}, 'Models'), models.models.length ? h('table', {}, h('thead', {}, h('tr', {}, h('th', {}, 'Model'), h('th.n', {}, 'Runs'), h('th.n', {}, 'Tokens'))), h('tbody', {}, models.models.map((m) => h('tr', {}, h('td', {}, m.model_id, h('div.muted.small', {}, m.model_provider)), h('td.n', {}, compact(m.runs_count)), h('td.n', {}, compact(m.total_tokens)))))) : h('p.muted', {}, 'No model was used in this period.')))),
    h('p.muted.small', { style: 'margin-top:14px' }, 'Days are counted in UTC. Runs started by a team or a workflow count as runs of their own.')];
}

// ---- settings ----------------------------------------------------------------------------------

export async function settings() {
  const [info, models] = await Promise.all([get('/info'), get('/models')]);
  const theme = select([['', 'Same as the system'], ['light', 'Light'], ['dark', 'Dark']], localStorage.getItem('chronos.theme') || '', { onchange: (e) => { localStorage.setItem('chronos.theme', e.target.value); applyTheme(); } });
  return [head('Settings'),
    h('section', {}, h('h2', {}, 'Models'), h('p.muted', { style: 'margin-bottom:10px;max-width:70ch' }, 'Keys are read from the environment or from a file named .env in the folder where you start Chronos. They are never stored in the database or sent to this page. Restart Chronos after a change.'),
      h('div.list', {}, models.providers.map((p) => h('div', {}, h('div.grow', {}, h('b', {}, p.name), h('div.muted.small', {}, p.name === 'Demo' ? 'Offline rules for trying the dashboard. Not a language model.' : h('code', {}, p.env))), models.default.provider === p.name && h('span.tag', {}, `Default: ${models.default.id}`), p.configured ? state('OK', 'Ready') : h('span.muted.small', {}, 'No key'))))),
    h('section.form', {}, h('h2', {}, 'Appearance'), h('div.two', {}, field('Theme', theme))),
    info.auth_mode !== 'none' && h('section', {}, h('h2', {}, 'Key'), h('p.muted', { style: 'margin-bottom:10px' }, 'This browser remembers the key.'), h('button', { disabled: !getKey(), onclick: () => { setKey(''); route(); } }, 'Forget the key')),
    h('section', {}, h('h2', {}, 'About'), h('p', {}, `Chronos ${info.version}`, info.data_path && [', data in ', h('code', {}, info.data_path)]), h('p.muted', { style: 'margin-top:6px;max-width:70ch' }, 'Licensed under Apache 2.0. See the files LICENSE and NOTICE that come with Chronos.'))].filter(Boolean);
}
export function applyTheme() {
  const t = localStorage.getItem('chronos.theme');
  if (t) document.documentElement.dataset.theme = t; else delete document.documentElement.dataset.theme;
}
applyTheme();
