// The library of agents, teams and workflows, and the editor for them.
import { act, api, check, confirm, empty, field, get, h, head, post, select, time, toast } from './lib.js';
import { go, route } from './app.js';

const LABEL = { agent: 'agent', team: 'team', workflow: 'workflow' };

export async function library() {
  const [agents, teams, workflows] = await Promise.all([get('/agents'), get('/teams'), get('/workflows')]);
  const part = (kind, title, list, about) => h('section', {}, h('div.row', {}, h('h2.grow', {}, title), h('a.button', { href: `#/edit/${kind}` }, `New ${LABEL[kind]}`)),
    list.length ? h('div.list', {}, list.map((c) => h('div', {}, h('div.grow', {}, h('a.main', { href: `#/edit/${kind}/${encodeURIComponent(c.id)}` }, c.name), h('div.muted.small', {}, c.description || '')),
      h('span.tag', {}, kind === 'workflow' ? `${c.steps.length} steps` : kind === 'team' ? `${c.members.length} members` : c.model.model), h('a.button', { href: `#/chat/${kind}/${encodeURIComponent(c.id)}` }, 'Chat')))) : empty(about));
  return [head('Agents and teams', 'Agents answer with a model and tools. Teams share work between agents. Workflows run fixed steps.'),
    part('agent', 'Agents', agents, 'No agents yet.'), part('team', 'Teams', teams, 'A team has a leader that gives work to its members.'), part('workflow', 'Workflows', workflows, 'A workflow runs the same steps every time.')];
}

function modelFields(model, models) {
  const usable = models.providers.filter((p) => p.configured || p.name.toLowerCase() === model?.provider?.toLowerCase());
  const known = usable.find((p) => p.name.toLowerCase() === model?.provider?.toLowerCase());
  const provider = select([['', `Default (${models.default.id})`], ...usable.map((p) => [p.name, p.configured ? p.name : `${p.name} (not set up)`])], known?.name || '', { onchange: change });
  const id = h('input', { list: 'models', value: model?.id || '' }), options = h('datalist', { id: 'models' });
  const effort = select([['', 'Default (medium)'], ['low', 'Low'], ['medium', 'Medium'], ['high', 'High'], ['xhigh', 'Extra high'], ['max', 'Maximum']], model?.effort || '');
  const idBox = field('Model', h('div', {}, id, options)), effortBox = field('Effort', effort, 'How hard Claude thinks.');
  function change(e) {
    const p = usable.find((x) => x.name === provider.value);
    options.replaceChildren(...(p?.models || []).map((m) => h('option', { value: m })));
    if (e) id.value = p?.default_model || '';
    idBox.hidden = !p; id.required = !!p; effortBox.hidden = p?.name !== 'Anthropic';
  }
  change();
  return [h('div.two', {}, field('Provider', provider), idBox, effortBox), () => (provider.value ? { ...(provider.value === known?.name ? model : {}), provider: provider.value, id: id.value.trim(), effort: provider.value === 'Anthropic' && effort.value ? effort.value : undefined } : undefined)];
}

/** Edits the steps of a workflow. Parallel, condition and loop steps hold steps of their own. */
function stepList(steps, people, depth = 0) {
  const box = h('div.stack', {}), rows = [];
  const draw = () => box.replaceChildren(...rows.map((r) => r.el), h('div.row', {}, [['Step', 'Add step'], ...(depth < 2 ? [['Parallel', 'Add parallel steps'], ['Condition', 'Add condition'], ['Loop', 'Add loop']] : [])].map(([type, label]) => h('button.slim', { type: 'button', onclick: () => { rows.push(row({ type, name: '', steps: [] })); draw(); rows.at(-1).el.querySelector('input').focus(); } }, label))));
  function row(s) {
    const name = h('input', { value: s.name, required: true });
    const r = {};
    const move = (by) => () => { const i = rows.indexOf(r), j = i + by; if (j >= 0 && j < rows.length) { rows.splice(j, 0, rows.splice(i, 1)[0]); draw(); } };
    const top = (label, ...more) => h('div.box.stack', {}, h('div.row', {}, h('b.grow', {}, label), h('button.slim', { type: 'button', onclick: move(-1) }, 'Up'), h('button.slim', { type: 'button', onclick: move(1) }, 'Down'), h('button.slim.danger', { type: 'button', onclick: () => { rows.splice(rows.indexOf(r), 1); draw(); } }, 'Remove')), more);
    if (s.type === 'Step') {
      const who = select(people, s.team ? `team/${s.team}` : s.agent ? `agent/${s.agent}` : people[0]?.[0]), prompt = h('textarea', { value: s.prompt || '', rows: 2 });
      r.el = top('Step', h('div.two', {}, field('Name', name), field('Who does it', who)), field('Instructions for this step', prompt, 'Placed before the text from the previous step.'));
      r.read = () => { const [k, id] = who.value.split('/'); return { type: 'Step', name: name.value.trim(), [k]: id, prompt: prompt.value.trim() || undefined }; };
    } else {
      const inner = stepList(s.steps, people, depth + 1);
      const contains = h('input', { value: s.contains || '', required: true }), until = h('input', { value: s.until || '' }), times = h('input', { type: 'number', min: 1, max: 20, value: s.max_iterations ?? 3 });
      const more = { Parallel: [], Condition: [field('Run only if the text contains', contains)], Loop: [field('Stop when the text contains', until), field('Repeat at most', times)] }[s.type];
      r.el = top({ Parallel: 'At the same time', Condition: 'Only if', Loop: 'Repeat' }[s.type], h('div.two', {}, field('Name', name), more), inner.el);
      r.read = () => ({ type: s.type, name: name.value.trim(), steps: inner.read(), ...(s.type === 'Condition' ? { contains: contains.value } : s.type === 'Loop' ? { until: until.value || undefined, max_iterations: +times.value } : {}) });
    }
    return r;
  }
  rows.push(...steps.map(row));
  draw();
  return { el: box, read: () => rows.map((r) => r.read()) };
}

export async function editor([kind = 'agent', id]) {
  if (!LABEL[kind]) kind = 'agent';
  const at = `/components/${encodeURIComponent(id || '')}`;
  const [models, registry, agents, teams, doc, versions] = await Promise.all([get('/models'), get('/registry?resource_type=toolkit&limit=100'), get('/agents'), get('/teams'), id ? get(at) : null, id ? get(`${at}/configs`) : []]);
  const config = versions.find((v) => v.version === doc.current_version)?.config || {};
  const name = h('input', { value: doc?.name || '', required: true, maxlength: 80 }), about = h('input', { value: doc?.description || '' });
  const parts = [h('div.two', {}, field('Name', name), field('Description', about))];
  let read;
  if (kind === 'workflow') {
    const people = [...agents.map((a) => [`agent/${a.id}`, a.name]), ...teams.map((t) => [`team/${t.id}`, `${t.name} (team)`])];
    if (!people.length) return [head('New workflow'), empty('A workflow needs at least one agent to run its steps.', h('a.button.primary', { href: '#/edit/agent' }, 'Create an agent'))];
    const steps = stepList(config.steps || [{ type: 'Step', name: '' }], people);
    parts.push(h('div.stack', {}, h('h2', {}, 'Steps'), h('p.muted', {}, 'Each step receives the text that the step before it produced.'), steps.el));
    read = () => ({ ...config, steps: steps.read() });
  } else {
    const [modelBox, model] = modelFields(config.model, models);
    const text = h('textarea', { rows: 6, value: Array.isArray(config.instructions) ? config.instructions.join('\n') : config.instructions || '' });
    const kits = registry.data.map((t) => ({ ...t, box: h('input', { type: 'checkbox', checked: (config.tools || []).includes(t.id), onchange: asks }) }));
    const flag = (k, off) => h('input', { type: 'checkbox', checked: config[k] ?? off });
    const knowledge = flag('knowledge', false), memory = flag('memory', false), history = flag('add_history_to_context', true);
    const runs = h('input', { type: 'number', min: 1, max: 100, value: config.num_history_runs ?? 5 }), turns = h('input', { type: 'number', min: 1, max: 100, value: config.max_turns ?? 20 });
    const chosen = new Set(config.confirm_tools || []), askBox = h('fieldset', {});
    function asks() {
      const fns = kits.filter((k) => k.box.checked).flatMap((k) => k.metadata.functions);
      askBox.replaceChildren(h('legend', {}, 'Ask me before using'), ...(fns.length ? fns.map((f) => check(f.name.replaceAll('_', ' '), h('input', { type: 'checkbox', disabled: f.requires_confirmation, checked: f.requires_confirmation || chosen.has(f.name), onchange: (e) => (e.target.checked ? chosen.add(f.name) : chosen.delete(f.name)) }), f.requires_confirmation ? 'Always asks.' : null)) : [h('p.muted.small', {}, 'Choose tools first.')]));
    }
    asks();
    let members, mode;
    if (kind === 'team') {
      const used = new Set(config.members || []);
      members = [...agents, ...teams.filter((t) => t.id !== id)].map((c) => ({ id: c.id, box: h('input', { type: 'checkbox', checked: used.has(c.id) }), c }));
      mode = select([['coordinate', 'Coordinate: the leader gives out tasks and writes the answer'], ['route', 'Route: one member answers'], ['broadcast', 'Broadcast: every member gets the same task']], config.mode || 'coordinate');
      parts.push(h('fieldset', {}, h('legend', {}, 'Members'), members.length ? members.map((m) => check(m.c.name, m.box, m.c.description)) : h('p.muted', {}, 'Create an agent first.')), field('How they work together', mode));
    }
    parts.push(field('Instructions', text, kind === 'team' ? 'How the leader should run the team.' : 'What this agent does and how it should answer.'), modelBox,
      h('fieldset', {}, h('legend', {}, 'Tools'), kits.map((k) => check(k.name.replaceAll('_', ' '), k.box, k.description))),
      h('fieldset', {}, h('legend', {}, 'Context'), check('Search the knowledge base', knowledge), check('Remember facts about the user', memory), check('See earlier messages of the session', history)),
      h('details', {}, h('summary', { style: 'cursor:pointer' }, 'More settings'), h('div.stack', { style: 'margin-top:12px' }, h('div.two', {}, field('Earlier runs to include', runs), field('Most model calls in one run', turns)), askBox)));
    read = () => ({ ...config, model: model(), instructions: text.value, tools: kits.filter((k) => k.box.checked).map((k) => k.id), confirm_tools: [...chosen], knowledge: knowledge.checked, memory: memory.checked, add_history_to_context: history.checked, num_history_runs: +runs.value, max_turns: +turns.value, ...(kind === 'team' ? { mode: mode.value, members: members.filter((m) => m.box.checked).map((m) => m.id) } : {}) });
  }
  const save = act(async () => {
    const next = read();
    if (doc) {
      // The settings are checked first, so a rejected change leaves the name alone too.
      if (JSON.stringify(next) !== JSON.stringify(config)) await post(`${at}/configs`, { config: next });
      await api('PATCH', at, { name: name.value, description: about.value });
      toast('Saved'); route();
    } else {
      const made = await post('/components', { name: name.value, description: about.value, component_type: kind, config: next });
      toast('Created'); go(`#/chat/${kind}/${encodeURIComponent(made.component_id)}`);
    }
  });
  return [head(doc ? doc.name : `New ${LABEL[kind]}`, null, doc && h('a.button', { href: `#/chat/${kind}/${encodeURIComponent(id)}` }, 'Chat'), doc && h('button.danger', { onclick: act(async () => {
    if (await confirm(`Delete ${doc.name}?`, 'Its past conversations stay.')) { await api('DELETE', at); go('#/library'); }
  }) }, 'Delete')),
  h('form.form', { onsubmit: save }, parts, h('div.row', {}, h('button.primary', {}, doc ? 'Save' : `Create ${LABEL[kind]}`))),
  versions.length > 1 && h('section', {}, h('h2', {}, 'Earlier versions'), h('div.list', {}, versions.map((v) => h('div', {}, h('span.grow', {}, `Version ${v.version}`), time(v.created_at), v.version === doc.current_version ? h('span.tag', {}, 'In use') : h('button.slim', { onclick: act(async () => { await post(`${at}/configs/${v.version}/set-current`); route(); }) }, 'Use this version')))))].filter(Boolean);
}
