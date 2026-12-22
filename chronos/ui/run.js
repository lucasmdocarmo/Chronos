// Draws a run, either live from its events or from its saved form.
import { act, h, markdown, plural, secs, state, stream, toast } from './lib.js';

const pretty = (v) => {
  if (v == null || v === '') return '';
  if (typeof v !== 'string') return JSON.stringify(v, null, 2);
  try { const p = JSON.parse(v); return typeof p === 'object' ? JSON.stringify(p, null, 2) : v; } catch { return v; }
};
const words = (name) => name.replaceAll('_', ' ');
const brief = (args) => Object.values(args || {}).map((v) => (typeof v === 'string' ? v : JSON.stringify(v))).join(', ').slice(0, 120);

/** One run: its text, reasoning, tool calls, approvals and the runs it started. */
class RunView {
  constructor(log, id, { kind, component, name, nested, step }) {
    Object.assign(this, { log, id, kind, component, name, nested, tools: new Map(), text: null });
    this.body = h('div.run', {});
    this.status = h('span', {});
    if (nested) {
      this.el = h('details.part', { open: true }, h('summary', {}, h('span.grow', {}, step ? `${step}: ${name}` : name), this.status), h('div.in', {}, this.body));
    } else {
      this.meta = h('span', {});
      this.el = h('article.run', { 'aria-label': `${name} answers` }, h('div.who', {}, name, this.meta), this.body, this.status);
    }
    this.show('RUNNING');
  }
  show(s) {
    this.state = s;
    // A call that has not ended shares the state of its run.
    for (const v of this.tools.values()) if (!v.ended) v.mark.replaceChildren(state(s));
    if (this.nested) this.status.replaceChildren(state(s));
    else this.status.replaceChildren(s === 'RUNNING' ? h('span.muted.small.dots', { role: 'status' }, 'Working') : s === 'CANCELLED' ? state(s) : '');
  }
  addText(piece) {
    if (!piece) return;
    if (!this.text) { this.text = { raw: '', el: h('div', {}) }; this.body.append(this.text.el); }
    this.text.raw += piece;
    this.log.dirty(this.text);
  }
  addThought(piece) {
    if (!piece) return;
    if (!this.thought) {
      this.thought = { raw: '', el: h('div', {}) };
      this.body.append(h('details.part', {}, h('summary', {}, h('span.grow', {}, 'Reasoning')), h('div.in.muted', {}, this.thought.el)));
    }
    this.thought.raw += piece;
    this.log.dirty(this.thought);
  }
  tool(t) {
    this.text = null; this.thought = null;
    let v = this.tools.get(t.tool_call_id);
    if (!v) {
      v = { mark: h('span', {}), inside: h('div.in', {}) };
      v.el = h('details.part', {}, h('summary', {}, h('span.grow', {}, words(t.tool_name), ' ', h('span.muted', {}, brief(t.tool_args))), v.mark), v.inside);
      this.tools.set(t.tool_call_id, v);
      this.body.append(v.el);
    }
    const ended = v.ended = t.result != null || t.tool_call_error != null;
    v.mark.replaceChildren(ended ? (t.tool_call_error ? state('FAILED') : state('COMPLETED', t.metrics?.duration != null ? secs(t.metrics.duration) : 'Finished')) : state('RUNNING'));
    v.inside.replaceChildren(h('div.muted.small', {}, 'Input'), h('pre', {}, pretty(t.tool_args)), ...(ended ? [h('div.muted.small', {}, 'Result'), h('pre', {}, pretty(t.result) || '(nothing)')] : []));
  }
  /** Asks about the calls that wait for a decision. The run goes on once all of them have one. */
  ask(tools) {
    this.askBox?.remove();
    const open = (tools || []).filter((t) => t.requires_confirmation && t.confirmed == null && t.result == null);
    if (!open.length) return;
    const decided = new Map();
    const note = h('input', { placeholder: 'Add a note for the agent (optional)', 'aria-label': 'Note for the agent' });
    const finish = async () => {
      const list = open.map((t) => ({ ...t, ...decided.get(t.tool_call_id) }));
      this.askBox.remove();
      this.show('RUNNING');
      try {
        await this.log.follow(`/${this.kind}s/${this.component}/runs/${this.id}/continue`, { tools: JSON.stringify(list), stream: 'true' });
      } catch (e) { toast(e.message); this.show('PAUSED'); this.ask(tools); }
    };
    this.askBox = h('div.approve', {}, h('h3', {}, open.length > 1 ? `${this.name} asks to do ${open.length} things` : `${this.name} asks to ${words(open[0].tool_name)}`),
      open.map((t) => {
        const box = h('div.stack', {}, open.length > 1 && h('b', {}, words(t.tool_name)), h('pre', {}, pretty(t.tool_args)));
        const row = h('div.row', {});
        const choose = (ok) => act(async () => {
          decided.set(t.tool_call_id, { confirmed: ok, confirmation_note: note.value.trim() || null });
          row.replaceChildren(state(ok ? 'approved' : 'rejected'));
          if (decided.size === open.length) await finish();
        });
        row.append(h('button.primary', { onclick: choose(true) }, 'Approve'), h('button', { onclick: choose(false) }, 'Reject'));
        box.append(row);
        return box;
      }), note);
    this.body.append(this.askBox);
  }
  end(s, { content, error, metrics } = {}) {
    this.askBox?.remove();
    if (error) this.body.append(h('p.fail', { role: 'alert' }, error));
    else if (content && !this.said) this.addText(content);
    this.show(s);
    if (this.nested && s === 'COMPLETED') this.el.open = false;
    if (this.meta && metrics) {
      const parts = [metrics.duration != null && secs(metrics.duration), metrics.total_tokens && plural(metrics.total_tokens, 'token')];
      this.meta.textContent = parts.filter(Boolean).join(', ');
    }
  }
}

export class RunLog {
  constructor(el, { onchange } = {}) {
    this.el = el; this.runs = new Map(); this.onchange = onchange || (() => {}); this.pending = new Set(); this.active = 0;
  }
  dirty(part) {
    this.pending.add(part);
    this.frame ??= requestAnimationFrame(() => {
      this.frame = null;
      const near = this.el.scrollHeight - this.el.scrollTop - this.el.clientHeight < 120;
      for (const p of this.pending) p.el.replaceChildren(markdown(p.raw));
      this.pending.clear();
      if (near) this.bottom();
    });
  }
  bottom() { this.el.scrollTop = this.el.scrollHeight; }
  question(text) { this.el.append(h('div.ask', {}, text)); this.bottom(); }
  async follow(path, fields) {
    this.active++; this.onchange();
    try { await stream(path, fields, (e) => this.event(e)); } finally { this.active--; this.onchange(); }
  }
  view(id, about) {
    let v = this.runs.get(id);
    if (!v) {
      v = new RunView(this, id, about);
      this.runs.set(id, v);
      const parent = about.parent && this.runs.get(about.parent);
      if (parent) { parent.text = null; parent.body.append(v.el); } else this.el.append(v.el);
    }
    return v;
  }
  event(e) {
    const near = this.el.scrollHeight - this.el.scrollTop - this.el.clientHeight < 120;
    const m = e.event.match(/^(Team|Workflow)?(?:Run)?(.*)$/);
    const kind = m[1]?.toLowerCase() || (e.event.match(/^(Step|Parallel|Condition|Loop)/) ? 'workflow' : 'agent');
    const v = this.view(e.run_id, { kind, component: e[`${kind}_id`], name: e[`${kind}_name`], nested: !!e.parent_run_id, parent: e.parent_run_id, step: e.step_name && kind !== 'workflow' ? e.step_name : null });
    if (v.nested && e.workflow_run_id && !e.step_name) v.step = null;
    switch (m[2]) {
      case 'Started': this.current ??= null; if (!v.nested) this.current = v; break;
      case 'Continued': v.askBox?.remove(); v.text = null; v.show('RUNNING'); break;
      case 'ModelRequestStarted': v.text = null; v.thought = null; break;
      case 'Content': v.addThought(e.reasoning_content); if (e.content) { v.said = true; v.addText(e.content); } break;
      case 'ToolCallStarted': case 'ToolCallCompleted': v.tool(e.tool); break;
      case 'Paused': v.show('PAUSED'); v.ask(e.tools); break;
      case 'Completed': v.end('COMPLETED', { content: e.content, metrics: e.metrics }); break;
      case 'Error': v.end('ERROR', { error: e.content || 'The run failed.' }); break;
      case 'Cancelled': v.end('CANCELLED'); break;
      case 'ConditionExecutionStarted': v.body.append(h('p.muted.small', {}, `${e.step_name}: ${e.condition_result ? 'the condition holds' : 'skipped, the condition does not hold'}`)); break;
      case 'ParallelExecutionStarted': v.body.append(h('p.muted.small', {}, `${e.step_name}: ${e.parallel_step_count} steps at the same time`)); break;
      case 'LoopExecutionStarted': v.body.append(h('p.muted.small', {}, `${e.step_name}: repeats up to ${e.max_iterations} times`)); break;
    }
    this.onchange();
    if (near) this.bottom();
  }
  /** Shows that the current run was stopped. A run that waits has no open stream that would say so. */
  stopped() {
    for (const v of this.runs.values()) if (v.state === 'PAUSED' && this.current?.el.contains(v.el)) v.end('CANCELLED');
    this.onchange();
  }
  /** Draws a saved run and everything under it. */
  saved(run, parent) {
    const kind = run.team_id ? 'team' : run.workflow_id && !run.agent_id ? 'workflow' : 'agent';
    const v = this.view(run.run_id, { kind, component: run[`${kind}_id`], name: run[`${kind}_name`] || run[`${kind}_id`], nested: !!parent, parent, step: run.step_name });
    v.addThought(run.reasoning_content);
    for (const t of run.tools || []) if (t.result != null || t.confirmed != null || !t.requires_confirmation) v.tool(t);
    for (const c of [...(run.member_responses || []), ...(run.step_executor_runs || [])]) this.saved(c, run.run_id);
    v.text = null;
    if (run.status === 'PAUSED') { v.show('PAUSED'); v.ask(run.tools); } else if (run.status === 'ERROR') v.end('ERROR', { error: run.content || 'The run failed.' });
    else if (run.status === 'RUNNING' || run.status === 'PENDING') { v.show('RUNNING'); if (!parent) this.current = v; } else v.end(run.status, { content: run.content, metrics: run.metrics });
    return v;
  }
}
