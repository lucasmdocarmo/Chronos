// Navigation and the pages for everyday use: home, chat, sessions, approvals, goals.
import { act, ago, api, confirm, dialog, empty, field, get, h, head, paged, plural, post, select, state, time, toast, when } from './lib.js';
import { RunLog } from './run.js';
import { editor, library } from './build.js';
import { evals, knowledge, memory, metrics, schedules, settings, trace, traces } from './data.js';

const NAV = [
  ['', 'Home'], ['chat', 'Chat'], ['approvals', 'Approvals'], ['goals', 'Goals'], null,
  ['library', 'Agents and teams'], ['knowledge', 'Knowledge'], ['memory', 'Memory'], ['schedules', 'Schedules'], null,
  ['sessions', 'Sessions'], ['traces', 'Traces'], ['evals', 'Evaluations'], ['metrics', 'Metrics'], null,
  ['settings', 'Settings'],
];
const PAGES = { '': home, chat, approvals, goals, library, edit: editor, knowledge, memory, schedules, sessions, traces, trace, evals, metrics, settings };
const PARENT = { edit: 'library', trace: 'traces' };
const main = document.getElementById('main'), nav = document.getElementById('nav'), menu = document.getElementById('menu');

/** Asks a page for its content. A slow page that the person has left is dropped. */
let turn = 0;
export async function route() {
  const mine = ++turn;
  const parts = location.hash.replace(/^#\/?/, '').split('/').map(decodeURIComponent);
  const name = parts[0] in PAGES ? parts[0] : '';
  drawNav(PARENT[name] || name);
  nav.classList.remove('open'); menu.setAttribute('aria-expanded', 'false');
  const alive = () => mine === turn;
  let content;
  try { content = await PAGES[name](parts.slice(1), alive); } catch (e) {
    content = h('div.pad', {}, empty(e.message, h('button', { onclick: route }, 'Try again')));
  }
  if (!alive()) return;
  main.className = name === 'chat' ? 'full' : '';
  main.replaceChildren(...[content].flat());
  document.title = `${main.querySelector('h1')?.textContent || 'Chat'} · Chronos`;
  main.dispatchEvent(new Event('shown'));
  window.scrollTo(0, 0);
}
export const go = (hash) => { if (location.hash === hash) route(); else location.hash = hash; };

let waiting = 0;
function drawNav(current) {
  nav.replaceChildren(h('a.brand', { href: '#/' }, h('img', { src: '/icon.svg', alt: '', width: 22, height: 22 }), 'Chronos'),
    ...NAV.map((x) => (x ? h('a.item', { href: `#/${x[0]}`, 'aria-current': x[0] === current ? 'page' : null }, x[1], x[0] === 'approvals' && waiting ? h('span.count', { 'aria-label': `${waiting} waiting` }, waiting) : null) : h('div.gap', {}))));
}
async function watch() {
  if (!document.hidden) {
    try {
      const { count } = await get('/approvals/count');
      if (count !== waiting) { waiting = count; const c = nav.querySelector('[aria-current]')?.getAttribute('href').slice(2) ?? ''; drawNav(c); }
    } catch { /* shown by the page itself */ }
  }
  setTimeout(watch, 4000);
}
menu.addEventListener('click', () => menu.setAttribute('aria-expanded', nav.classList.toggle('open')));
document.addEventListener('keydown', (e) => { if (e.key === 'Escape') nav.classList.remove('open'); });
addEventListener('hashchange', () => { document.querySelectorAll('dialog').forEach((d) => d.close()); route(); main.focus({ preventScroll: true }); });

// ---- home --------------------------------------------------------------------------------------

const everyone = async () => {
  const [agents, teams, workflows] = await Promise.all([get('/agents'), get('/teams'), get('/workflows')]);
  return [['agent', 'Agents', agents], ['team', 'Teams', teams], ['workflow', 'Workflows', workflows]];
};
function picker(groups, value, onchange) {
  return h('select', { 'aria-label': 'Who answers', onchange: (e) => onchange(e.target.value) },
    groups.filter((g) => g[2].length).map(([kind, label, list]) => h('optgroup', { label }, list.map((c) => h('option', { value: `${kind}/${c.id}`, selected: value === `${kind}/${c.id}` }, c.name)))));
}

async function home() {
  const [groups, attention, approvals, sessions, models] = await Promise.all([everyone(), get('/company/attention'), get('/approvals/count'), get('/sessions?limit=6'), get('/models')]);
  const all = groups.flatMap(([kind, , list]) => list.map((c) => ({ kind, ...c })));
  const needs = [
    [approvals.count, 'run needs your approval', 'runs need your approval', '#/approvals'],
    [attention.in_review, 'task is ready for review', 'tasks are ready for review', '#/goals'],
    [attention.proposals, 'proposed task to accept or drop', 'proposed tasks to accept or drop', '#/goals'],
    [attention.failed, 'task failed', 'tasks failed', '#/goals'],
  ].filter((x) => x[0]);
  return [head('Home'),
    h('div.stack', {},
      models.default.provider === 'Demo' && h('div.note', {}, h('span.grow', {}, h('b', {}, 'You are using the offline demo model. '), 'It follows simple rules and is not a language model. Add a provider key to get real answers.'), h('a.button', { href: '#/settings' }, 'Set up a model')),
      all.length ? h('form.box.stack', { onsubmit: (e) => { e.preventDefault(); const t = e.target.elements.text.value.trim(); if (t) { sessionStorage.setItem('chronos.ask', t); go(`#/chat/${e.target.elements.who.value}`); } } },
        h('textarea', { name: 'text', 'aria-label': 'Message', placeholder: 'Ask an agent, team or workflow…', rows: 2, onkeydown: sendOnEnter }),
        h('div.row', {}, h('div.grow', {}, Object.assign(picker(groups, null, () => {}), { name: 'who', style: 'width:auto;max-width:100%' })), h('button.primary', {}, 'Send'))) : empty('There are no agents yet.', h('a.button.primary', { href: '#/edit/agent' }, 'Create an agent'))),
    h('section', {}, h('h2', {}, 'Needs you'), needs.length ? h('div.list', {}, needs.map(([n, one, many, href]) => h('div', {}, h('a.main', { href }, plural(n, one, many))))) : h('p.muted', {}, 'Nothing is waiting for you.')),
    h('section', {}, h('div.row', {}, h('h2.grow', {}, 'Recent sessions'), h('a', { href: '#/sessions' }, 'All sessions')), sessions.data.length ? h('div.list', {}, sessions.data.map(sessionRow)) : h('p.muted', {}, 'Conversations you start appear here.'))];
}
function sendOnEnter(e) {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); e.target.form.requestSubmit(); }
}

// ---- chat --------------------------------------------------------------------------------------

async function chat([kind, id, session], alive) {
  const groups = await everyone();
  const first = groups.find((g) => g[2].length);
  if (!first) return h('div.pad', {}, h('h1', {}, 'Chat'), empty('There is nobody to talk to yet.', h('a.button.primary', { href: '#/edit/agent' }, 'Create an agent')));
  if (!id) { [kind, , [{ id }]] = first; history.replaceState(null, '', `#/chat/${kind}/${id}`); }
  const who = groups.find((g) => g[0] === kind)?.[2].find((c) => c.id === id);
  let sid = session || null;
  const runs = sid ? await get(`/sessions/${encodeURIComponent(sid)}/runs?type=${kind}`) : [];

  const el = h('div.log', { tabindex: 0, 'aria-label': 'Conversation' });
  const intro = h('div.stack', {}, h('h1', {}, who?.name ?? id), h('p.muted', {}, who?.description || (who ? 'Write a message to begin.' : 'This one was deleted. You can still read the conversation.')));
  const text = h('textarea', { rows: 1, 'aria-label': 'Message', placeholder: `Message ${who?.name ?? ''}`, onkeydown: sendOnEnter, oninput: grow, disabled: !who });
  function grow() { text.style.height = 'auto'; text.style.height = `${text.scrollHeight + 2}px`; }
  const button = h('button.primary', { style: 'height:44px', disabled: !who }, 'Send');
  const stop = h('button', { type: 'button', style: 'height:44px', hidden: true, onclick: act(async () => { if (log.current) { await post(`/${kind}s/${encodeURIComponent(id)}/runs/${log.current.id}/cancel`); log.stopped(); } }) }, 'Stop');
  const log = new RunLog(el, { onchange: update });
  function update() {
    const busy = log.active > 0 || ['RUNNING', 'PAUSED'].includes(log.current?.state);
    button.hidden = busy; stop.hidden = !busy || !log.current;
  }
  async function send(message) {
    intro.remove();
    log.question(message);
    const known = sid;
    sid ??= crypto.randomUUID?.() ?? `s-${Date.now()}-${Math.random().toString(36).slice(2)}`;
    // The address names the session at once, so reloading the page keeps the conversation.
    if (!known) history.replaceState(null, '', `#/chat/${kind}/${encodeURIComponent(id)}/${sid}`);
    try {
      await log.follow(`/${kind}s/${encodeURIComponent(id)}/runs`, { message, session_id: sid, stream: 'true' });
    } catch (e) {
      el.append(h('p.fail', { role: 'alert' }, e.message)); log.bottom();
      if (!text.value) { text.value = message; grow(); }
    }
  }
  const form = h('form', { onsubmit: (e) => { e.preventDefault(); const t = text.value.trim(); if (t && !button.hidden && who) { text.value = ''; grow(); send(t); } } }, text, button, stop);
  if (!runs.length) el.append(intro);
  for (const r of runs) { el.append(h('div.ask', {}, r.run_input)); log.saved(r); }
  update();

  // A run started elsewhere, or before the page was reloaded, is followed by asking again.
  const last = runs.at(-1);
  if (last && ['RUNNING', 'PENDING'].includes(last.status)) {
    const poll = async () => {
      if (!alive()) return;
      const r = await get(`/${kind}s/${encodeURIComponent(id)}/runs/${last.run_id}`).catch(() => null);
      if (r && !['RUNNING', 'PENDING'].includes(r.status)) return void route();
      setTimeout(poll, 2000);
    };
    setTimeout(poll, 1500);
  }
  addEventListenerOnce(() => {
    log.bottom(); grow();
    const ask = sessionStorage.getItem('chronos.ask');
    sessionStorage.removeItem('chronos.ask');
    if (ask) send(ask); else if (matchMedia('(min-width: 821px)').matches) text.focus();
  });
  return [h('div.chat-head', {}, picker(groups, `${kind}/${id}`, (v) => go(`#/chat/${v}`)), h('div.grow', {}),
    who && h('a.button', { href: `#/edit/${kind}/${encodeURIComponent(id)}` }, 'Edit'), h('button', { onclick: () => go(`#/chat/${kind}/${encodeURIComponent(id)}`) }, 'New chat')), el, h('div.compose', {}, form)];
}
const addEventListenerOnce = (fn) => main.addEventListener('shown', fn, { once: true });

// ---- sessions ----------------------------------------------------------------------------------


function sessionRow(s) {
  const comp = s[`${s.session_type}_id`];
  return h('div', {}, h('a.main.grow', { href: `#/chat/${s.session_type}/${encodeURIComponent(comp)}/${encodeURIComponent(s.session_id)}` }, s.session_name || 'Untitled'), h('span.tag', {}, comp), time(s.updated_at));
}
async function sessions([type]) {
  const name = h('input', { type: 'search', placeholder: 'Search by name', 'aria-label': 'Search by name', style: 'width:220px', oninput: () => { clearTimeout(name.t); name.t = setTimeout(load, 250); } });
  const box = h('div', {});
  let n = 0;
  async function load() {
    const mine = ++n;
    const q = `${type ? `type=${type}&` : ''}session_name=${encodeURIComponent(name.value.trim())}`;
    const content = await paged(`/sessions?${q}`, (s) => {
      const row = sessionRow(s);
      const at = `/sessions/${encodeURIComponent(s.session_id)}`;
      row.append(h('button.slim', { onclick: act(async () => {
        const i = h('input', { value: s.session_name || '', required: true });
        if (await dialog('Rename session', field('Name', i), { save: () => post(`${at}/rename?type=${s.session_type}`, { session_name: i.value }) })) { s.session_name = i.value; row.querySelector('a').textContent = i.value; }
      }) }, 'Rename'), h('button.slim.danger', { onclick: act(async () => {
        if (await confirm('Delete this session?', 'Its messages and traces are removed for good.')) { await api('DELETE', `${at}?type=${s.session_type}`); row.remove(); }
      }) }, 'Delete'));
      return row;
    }, empty(name.value || type ? 'No session matches.' : 'No conversations yet.', h('a.button', { href: '#/chat' }, 'Start a chat')));
    if (mine === n) box.replaceChildren(content);
  }
  await load();
  return [head('Sessions', 'Every conversation with an agent, a team or a workflow.', name, select([['', 'All kinds'], ['agent', 'Agents'], ['team', 'Teams'], ['workflow', 'Workflows']], type || '', { 'aria-label': 'Kind', style: 'width:auto', onchange: (e) => go(`#/sessions/${e.target.value}`) })), box];
}

// ---- approvals ---------------------------------------------------------------------------------

async function approvals([show]) {
  const past = show === 'past';
  const list = await paged(`/approvals${past ? '' : '?status=pending'}`, (a) => {
    const kind = a.source_type, id = a[`${kind}_id`];
    if (past || a.status !== 'pending') return h('div', {}, h('div.grow', {}, h('b', {}, `${a.source_name}: ${(a.tool_name || '').replaceAll('_', ' ')}`), h('div.muted.small', {}, Object.values(a.tool_args || {}).map(String).join(', ').slice(0, 160))), state(a.status), time(a.resolved_at || a.created_at));
    const tools = a.requirements.map((r) => r.tool_execution);
    const row = h('div', { style: 'display:grid;gap:10px' });
    const decide = (ok) => act(async () => {
      const note = row.querySelector('input')?.value.trim() || null;
      const f = new FormData();
      f.append('tools', JSON.stringify(tools.map((t) => ({ ...t, confirmed: ok, confirmation_note: note }))));
      f.append('stream', 'false');
      row.replaceChildren(h('div.row', {}, state(ok ? 'approved' : 'rejected'), h('span.muted', {}, 'The run is continuing.')));
      try {
        const r = await api('POST', `/${kind}s/${encodeURIComponent(id)}/runs/${a.run_id}/continue`, f);
        if (r.status === 'PAUSED') return void route(); // It asks for something else now.
        row.replaceChildren(h('div.row', {}, state(ok ? 'approved' : 'rejected'), h('span.muted', {}, `${a.source_name} has continued.`), a.session_type !== null && openLink(a)));
      } catch (e) { toast(e.message); route(); }
    });
    row.append(h('div.row', {}, h('h3.grow', {}, `${a.source_name} asks to ${tools.map((t) => t.tool_name.replaceAll('_', ' ')).join(', ')}`), openLink(a), time(a.created_at)),
      ...tools.map((t) => h('pre', {}, JSON.stringify(t.tool_args, null, 2))),
      h('div.row', {}, h('button.primary', { onclick: decide(true) }, tools.length > 1 ? 'Approve all' : 'Approve'), h('button', { onclick: decide(false) }, tools.length > 1 ? 'Reject all' : 'Reject'), h('input', { style: 'flex:1;min-width:200px;width:auto', placeholder: 'Add a note for the agent (optional)', 'aria-label': 'Note for the agent' })));
    return row;
  }, empty(past ? 'No approvals yet.' : 'Nothing is waiting for approval.'));
  return [head('Approvals', 'Agents stop here before they write files, delete files or run commands.', past ? h('a.button', { href: '#/approvals' }, 'Waiting') : h('a.button', { href: '#/approvals/past' }, 'History')), list];
}
const openLink = (a) => h('button.slim', { onclick: act(async () => {
  const s = await get(`/sessions/${encodeURIComponent(a.session_id)}`);
  go(`#/chat/${s.session_type}/${encodeURIComponent(s[`${s.session_type}_id`])}/${encodeURIComponent(s.session_id)}`);
}) }, 'Open conversation');

// ---- goals -------------------------------------------------------------------------------------

const LANES = [['backlog', 'Proposed'], ['ready', 'Ready'], ['in_progress', 'In progress'], ['in_review', 'In review'], ['done', 'Done']];
async function goals([goalId], alive) {
  const [{ data: list }, groups] = await Promise.all([get('/company/goals?limit=100'), everyone()]);
  const goal = list.find((g) => g.id === goalId);
  const { data: tasks } = await get(`/company/tasks?limit=300${goal ? `&goal_id=${goal.id}` : ''}`);
  const names = Object.fromEntries(list.map((g) => [g.id, g.name]));
  const editGoal = (g) => act(async () => {
    const name = h('input', { value: g?.name || '', required: true }), objective = h('textarea', { value: g?.objective || '' });
    const saved = await dialog(g ? 'Edit goal' : 'New goal', h('div.body', {}, field('Name', name), field('What does success look like?', objective)), { save: () => (g ? api('PATCH', `/company/goals/${g.id}`, { name: name.value, objective: objective.value }) : post('/company/goals', { name: name.value, objective: objective.value })),
      extra: g && h('button.danger', { type: 'button', onclick: act(async (e) => { await api('DELETE', `/company/goals/${g.id}`); e.target.closest('dialog')?.close(); go('#/goals'); }) }, 'Delete goal') });
    if (saved?.id) go(`#/goals/${saved.id}`);
  });
  const editTask = act(async () => {
    const saved = await taskForm(null, list, groups, goal?.id);
    if (saved) route();
  });
  const board = h('div.board', {}, LANES.map(([key, label]) => {
    const mine = tasks.filter((t) => t.status === key);
    return h('div.lane', {}, h('h3', {}, label, h('span', {}, mine.length)), mine.map((t) => h('button.card', { onclick: () => openTask(t.id, list, groups) }, h('b', {}, t.title), !goal && h('span.muted.small', {}, names[t.goal_id] || ''), t.pending_approvals?.length ? state('PAUSED') : key === 'in_progress' ? state('RUNNING') : t.last_run?.status === 'ERROR' ? state('ERROR', 'Last run failed') : null)));
  }));
  // The board follows running tasks, but does not change under an open dialog.
  const follow = () => setTimeout(() => { if (alive()) { if (document.querySelector('dialog')) follow(); else route(); } }, 3000);
  if (tasks.some((t) => t.status === 'in_progress')) follow();
  return [head('Goals', goal?.objective || 'Give work to agents and review what they return.', h('button', { onclick: editGoal(null) }, 'New goal'), list.length > 0 && h('button.primary', { onclick: editTask }, 'New task')),
    list.length ? h('div.stack', {}, h('div.row', {}, select([['', 'All goals'], ...list.map((g) => [g.id, g.name])], goal?.id || '', { 'aria-label': 'Goal', style: 'width:auto;max-width:100%', onchange: (e) => go(`#/goals/${e.target.value}`) }), goal && h('button', { onclick: editGoal(goal) }, 'Edit goal')), board) : empty('A goal groups the tasks that move it forward.', h('button.primary', { onclick: editGoal(null) }, 'Create a goal'))];
}

function taskForm(t, goalList, groups, goalId) {
  const title = h('input', { value: t?.title || '', required: true }), brief = h('textarea', { value: t?.brief || '' });
  const goal = select(goalList.map((g) => [g.id, g.name]), t?.goal_id || goalId);
  const who = h('select', {}, h('option', { value: '' }, 'Decide later'), groups.map(([kind, label, list]) => h('optgroup', { label }, list.map((c) => h('option', { value: `${kind}/${c.id}`, selected: t?.executor_id === c.id && t?.executor_type === kind }, c.name)))));
  return dialog(t ? 'Edit task' : 'New task', h('div.body', {}, field('Title', title), field('Brief', brief, 'What to do, and anything the agent needs to know.'), h('div.two', {}, field('Goal', goal), field('Who does it', who))), {
    save: () => {
      const [executor_type, executor_id] = who.value ? who.value.split('/') : [null, null];
      const body = { title: title.value, brief: brief.value, goal_id: goal.value, executor_type, executor_id };
      return t ? api('PATCH', `/company/tasks/${t.id}`, body) : post('/company/tasks', { ...body, status: executor_id ? 'ready' : 'backlog' });
    },
  });
}

async function openTask(id, goalList, groups) {
  const t = await get(`/company/tasks/${id}`).catch((e) => toast(e.message));
  if (!t) return;
  const { data: runs } = await get(`/company/tasks/${id}/runs?limit=5`);
  const can = Object.fromEntries(t.allowed_transitions.map((x) => [x.target, x]));
  const shut = (e) => e.target.closest('dialog').close();
  const move = (target, reason) => act(async (e) => { await post(`/company/tasks/${id}/transitions`, { target, reason }); shut(e); route(); });
  const note = h('textarea', { rows: 2, 'aria-label': 'What should change', placeholder: 'What should change?' });
  const last = runs[0];
  const log = h('div.stack', {});
  if (last) new RunLog(log, { onchange: () => {} }).saved(last);
  const buttons = [];
  if (t.status === 'backlog') buttons.push(can.ready?.allowed && h('button.primary', { type: 'button', onclick: move('ready', 'Accepted') }, 'Accept'));
  if (t.status === 'ready') buttons.push(can.in_progress && h('button.primary', { type: 'button', disabled: !can.in_progress.allowed, title: can.in_progress.reason, onclick: act(async (e) => { await post(`/company/tasks/${id}/runs`); shut(e); route(); }) }, 'Start'));
  if (t.status === 'in_review') buttons.push(h('button.primary', { type: 'button', onclick: move('done', 'Accepted the result') }, 'Mark as done'), h('button', { type: 'button', onclick: act(async (e) => { if (!note.value.trim()) throw new Error('Say what should change first.'); await post(`/company/tasks/${id}/transitions`, { target: 'in_progress', reason: note.value.trim() }); shut(e); route(); }) }, 'Send back'));
  if (t.status === 'in_progress' && last) buttons.push(h('button', { type: 'button', onclick: act(async (e) => { await post(`/${t.executor_type}s/${encodeURIComponent(t.executor_id)}/runs/${last.run_id}/cancel`); shut(e); setTimeout(route, 400); }) }, 'Stop the run'));
  await dialog(t.title, h('div.body', {}, t.brief && h('p', { style: 'white-space:pre-wrap' }, t.brief),
    h('p.muted.small', {}, [t.executor_id ? `Given to ${t.executor_id}` : 'Nobody is chosen yet', `created ${ago(t.created_at)}`].join(', ')),
    last && log, t.status === 'in_review' && note,
    h('div.row', {}, buttons, t.status !== 'in_progress' && h('button', { type: 'button', onclick: async (e) => { shut(e); if (await taskForm(t, goalList, groups)) route(); } }, 'Edit'), can.cancelled?.allowed && t.status !== 'in_progress' && h('button', { type: 'button', onclick: move('cancelled', 'No longer needed') }, 'Drop'), t.status !== 'in_progress' && h('button.danger', { type: 'button', onclick: act(async (e) => { await api('DELETE', `/company/tasks/${id}`); shut(e); route(); }) }, 'Delete')),
    t.transitions.length > 1 && h('details', {}, h('summary.small.muted', {}, 'History'), h('div.stack.small', { style: 'gap:4px;margin-top:8px' }, t.transitions.map((x) => h('div', {}, `${when(x.created_at)}: ${LANES.find((l) => l[0] === x.target)?.[1] || x.target}`, x.reason ? `. ${x.reason}` : ''))))), { ok: null, cancel: 'Close' });
}

route();
watch();
