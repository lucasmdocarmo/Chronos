//! Runs agents, teams and workflows. Every run is a row in `runs` that is saved whenever its state
//! changes, so a run that waits for approval can continue later, even after a restart.
//!
//! A paused run keeps what it needs in `_state`: the tool calls that wait, and for teams and
//! workflows the member runs they wait on. When a member run ends, its parent continues.
use crate::{
    config::{Component, Config, Kind, Mode, Step},
    db::{Db, Query},
    error::ApiError,
    goals,
    models::{self, Delta, Models, Request, ToolCall, ToolDef, Usage},
    tools::{self, ToolContext},
    trace::Span,
    util,
};
use futures::future::{BoxFuture, join_all};
use serde_json::{Map, Value, json};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

const MAX_DEPTH: usize = 5;
const PAUSED_TEXT: &str = "I have tools to execute, but I need confirmation.";

pub type Events = mpsc::UnboundedSender<Value>;

/// For each tool call that waited: whether it may run, and an optional note from the person.
pub type Decisions = HashMap<String, (bool, Option<String>)>;

pub struct Engine {
    pub db: Arc<Db>,
    pub workspace: PathBuf,
    models: Models,
    running: Mutex<HashMap<String, CancellationToken>>,
}

#[derive(Default, Clone)]
pub struct RunOptions {
    pub session_id: Option<String>,
    pub user_id: Option<String>,
    pub task_id: Option<String>,
}

/// A run that has started in the background.
pub struct Started {
    pub run_id: String,
    pub session_id: String,
    pub events: mpsc::UnboundedReceiver<Value>,
    pub done: oneshot::Receiver<Value>,
}

/// What a run needs to know about where it runs.
#[derive(Clone)]
struct Ctx {
    run_id: String,
    session_id: String,
    user_id: Option<String>,
    parent_run: Option<String>,
    parent_span: Option<String>,
    trace_id: String,
    depth: usize,
    /// Fields added to every event, such as the workflow step a run belongs to.
    extra: Value,
    task_id: Option<String>,
    events: Events,
    cancel: CancellationToken,
}

enum Outcome {
    Done { text: String, error: bool, child: Option<String>, stop: bool },
    /// Waits on these member runs.
    Waiting(Vec<String>),
}

fn terminal(status: &str) -> bool {
    matches!(status, "COMPLETED" | "ERROR" | "CANCELLED")
}

fn status(run: &Value) -> &str {
    run["status"].as_str().unwrap_or("")
}

fn message(role: &str, content: &str) -> Value {
    json!({"id": util::new_id(), "role": role, "content": content, "from_history": false, "stop_after_tool_call": false, "created_at": util::now()})
}

/// The tool record used in events, in `run.tools` and in approvals.
fn tool_record(call_id: &str, name: &str, args: &Value) -> Value {
    let mut v = json!({"tool_call_id": call_id, "tool_name": name, "tool_args": args, "stop_after_tool_call": false, "created_at": util::now()});
    for key in [
        "tool_call_error", "result", "metrics", "toolkit", "child_run_id", "requires_confirmation", "confirmed", "confirmation_note",
        "requires_user_input", "user_input_schema", "user_feedback_schema", "answered", "external_execution_required",
        "external_execution_silent", "approval_type", "approval_id", "parent_tool_call_id", "pause_source", "pause_id",
        "requires_url_action", "url_requests",
    ] {
        v[key] = Value::Null;
    }
    v
}

fn add_usage(run: &mut Value, usage: Usage, model: &str, provider: &str) {
    let m = &mut run["metrics"];
    let mut add = |key: &str, n: i64| {
        if n > 0 || matches!(key, "input_tokens" | "output_tokens" | "total_tokens") {
            m[key] = json!(m[key].as_i64().unwrap_or(0) + n);
        }
    };
    add("input_tokens", usage.input);
    add("output_tokens", usage.output);
    add("total_tokens", usage.input + usage.output);
    add("reasoning_tokens", usage.reasoning);
    add("cache_read_tokens", usage.cache_read);
    add("cache_write_tokens", usage.cache_write);
    let detail = json!({"input_tokens": m["input_tokens"], "output_tokens": m["output_tokens"], "total_tokens": m["total_tokens"], "id": model, "provider": provider});
    m["details"] = json!({"model": [detail]});
}

/// A run as the API returns it: without the engine's own state.
pub fn public(db: &Db, run: &Value) -> Value {
    let mut out = util::drop_nulls(run.clone());
    if let Some(map) = out.as_object_mut() {
        map.remove("_state");
    }
    let children = |id: &Value| -> Vec<Value> {
        db.rows("SELECT data FROM runs WHERE parent_run_id=?1 ORDER BY created_at, rowid", std::slice::from_ref(id))
            .unwrap_or_default()
            .iter()
            .map(|r| public(db, &crate::db::parse(r["data"].as_str().unwrap_or("null"))))
            .collect()
    };
    if out.get("team_id").is_some() {
        out["member_responses"] = json!(children(&run["run_id"]));
    } else if out.get("workflow_id").is_some() {
        out["step_executor_runs"] = json!(children(&run["run_id"]));
    }
    out
}

impl Ctx {
    fn emit(&self, comp: &Component, name: &str, fields: Value) {
        let kind = comp.kind.as_str();
        let event = match (comp.kind, name) {
            (Kind::Team, n) => format!("Team{n}"),
            (Kind::Workflow, n) => n.replace("Run", "Workflow"),
            (Kind::Agent, n) => n.to_owned(),
        };
        let mut v = json!({"created_at": util::now(), "event": event, format!("{kind}_id"): comp.id, format!("{kind}_name"): comp.name,
                           "run_id": self.run_id, "session_id": self.session_id, "nested_depth": self.depth});
        let map = v.as_object_mut().expect("object");
        if let Some(p) = &self.parent_run {
            map.insert("parent_run_id".into(), json!(p));
        }
        for part in [&self.extra, &fields] {
            for (k, x) in part.as_object().into_iter().flatten() {
                map.insert(k.clone(), x.clone());
            }
        }
        // Nobody may be listening any more; the run continues either way.
        let _ = self.events.send(v);
    }

    fn ids(&self, comp: &Component) -> Value {
        json!({"run_id": self.run_id, "session_id": self.session_id, "user_id": self.user_id, "kind": comp.kind.as_str(), "component_id": comp.id})
    }

    /// The context of a run started by this one.
    fn child(&self, span: &str, extra: Value) -> Self {
        Self {
            run_id: util::new_id(),
            parent_run: Some(self.run_id.clone()),
            parent_span: Some(span.into()),
            depth: self.depth + 1,
            extra,
            task_id: None,
            cancel: self.cancel.child_token(),
            ..self.clone()
        }
    }

    fn state(&self, span: &Span) -> Value {
        json!({"trace_id": self.trace_id, "span_id": span.id, "span_start": span.started(), "parent_span": self.parent_span,
               "depth": self.depth, "extra": self.extra, "task_id": self.task_id})
    }

    fn restore(run: &Value, events: Events, cancel: CancellationToken) -> Self {
        let s = &run["_state"];
        Self {
            run_id: util::str_of(run, "run_id").into(),
            session_id: util::str_of(run, "session_id").into(),
            user_id: util::opt_str(run, "user_id"),
            parent_run: util::opt_str(run, "parent_run_id"),
            parent_span: util::opt_str(s, "parent_span"),
            trace_id: util::str_of(s, "trace_id").into(),
            depth: s["depth"].as_u64().unwrap_or(0) as usize,
            extra: s["extra"].clone(),
            task_id: util::opt_str(s, "task_id"),
            events,
            cancel,
        }
    }
}

impl Engine {
    pub fn new(db: Arc<Db>, workspace: PathBuf) -> Self {
        Self { db, workspace, models: Models::new(), running: Mutex::default() }
    }

    pub fn models(&self) -> &Models {
        &self.models
    }

    fn track(&self, run_id: &str) -> CancellationToken {
        let token = CancellationToken::new();
        self.running.lock().unwrap().insert(run_id.into(), token.clone());
        token
    }

    fn untrack(&self, run_id: &str) {
        self.running.lock().unwrap().remove(run_id);
    }

    /// Starts a run in the background. It keeps going if the caller goes away.
    pub fn start(self: &Arc<Self>, kind: Kind, id: &str, input: String, o: RunOptions) -> Result<Started, ApiError> {
        let comp = Component::require(&self.db, kind, id)?;
        let session_id = o.session_id.filter(|s| !s.is_empty()).unwrap_or_else(util::new_id);
        if let Some(s) = self.db.session(&session_id)?
            && (s["type"] != kind.as_str() || s["component_id"] != *id)
        {
            return Err(ApiError::conflict(format!("Session {session_id} belongs to another component")));
        }
        self.db.ensure_session(&session_id, kind.as_str(), id, o.user_id.as_deref(), &input)?;
        let run_id = util::new_id();
        let (tx, events) = mpsc::unbounded_channel();
        let (done_tx, done) = oneshot::channel();
        let ctx = Ctx {
            run_id: run_id.clone(),
            session_id: session_id.clone(),
            user_id: o.user_id,
            parent_run: None,
            parent_span: None,
            trace_id: util::new_id().replace('-', ""),
            depth: 0,
            extra: Value::Null,
            task_id: o.task_id,
            events: tx,
            cancel: self.track(&run_id),
        };
        // The row exists before the caller learns the id, so that it can be read or cancelled at once.
        self.save(&comp, &self.blank(&comp, &input, &ctx, "PENDING"));
        let engine = self.clone();
        tokio::spawn(async move {
            let id = ctx.run_id.clone();
            let run = engine.execute(comp, input, ctx).await;
            engine.untrack(&id);
            let _ = done_tx.send(run);
        });
        Ok(Started { run_id, session_id, events, done })
    }

    fn save(&self, comp: &Component, run: &Value) {
        if let Err(e) = self.db.save_run(run, comp.kind.as_str(), &comp.id) {
            tracing::error!("could not save run {}: {e}", run["run_id"]);
        }
    }

    fn blank(&self, comp: &Component, input: &str, ctx: &Ctx, status: &str) -> Value {
        let kind = comp.kind.as_str();
        let mut run = json!({
            "run_id": ctx.run_id, format!("{kind}_id"): comp.id, format!("{kind}_name"): comp.name, "session_id": ctx.session_id,
            "parent_run_id": ctx.parent_run, "user_id": ctx.user_id, "content": null, "content_type": "str", "created_at": util::now(),
            "status": status, "metrics": {},
        });
        if comp.kind == Kind::Workflow {
            run["input"] = json!(input);
            run["metadata"] = json!({});
            for k in ["images", "videos", "audio", "files", "step_results"] {
                run[k] = json!([]);
            }
        } else {
            let m = comp.model();
            run["input"] = json!({"input_content": input});
            run["model"] = json!(m.id);
            run["model_provider"] = json!(m.provider);
            run["session_state"] = json!({});
            run["messages"] = json!([]);
            run["tools"] = json!([]);
        }
        run
    }

    fn execute(self: &Arc<Self>, comp: Component, input: String, ctx: Ctx) -> BoxFuture<'static, Value> {
        let engine = self.clone();
        Box::pin(async move {
            let mut run = engine.blank(&comp, &input, &ctx, "RUNNING");
            let kind = match comp.kind {
                Kind::Agent => "AGENT",
                Kind::Team => "TEAM",
                Kind::Workflow => "WORKFLOW",
            };
            let span = Span::start(&ctx.trace_id, ctx.parent_span.as_deref(), format!("{}.run", comp.name), kind, Some(input.clone()), ctx.ids(&comp));
            run["_state"] = ctx.state(&span);
            engine.save(&comp, &run);
            let (events, cancel) = (ctx.events.clone(), ctx.cancel.clone());
            let run = if comp.kind == Kind::Workflow {
                ctx.emit(&comp, "RunStarted", json!({}));
                engine.workflow(&comp, run, ctx, span).await
            } else {
                ctx.emit(&comp, "RunStarted", json!({"model": run["model"], "model_provider": run["model_provider"]}));
                let mut messages = Vec::new();
                let system = engine.system_prompt(&comp, &ctx);
                if !system.is_empty() {
                    messages.push(message("system", &system));
                }
                messages.extend(engine.history(&comp, &ctx));
                messages.push(message("user", &input));
                run["messages"] = json!(messages);
                engine.converse(&comp, run, ctx, span).await
            };
            engine.settle(&comp, run, &events, &cancel).await
        })
    }

    fn system_prompt(&self, comp: &Component, ctx: &Ctx) -> String {
        let c = comp.llm();
        let mut parts: Vec<String> = Vec::new();
        if comp.kind == Kind::Team {
            let members: Vec<String> = c
                .members
                .iter()
                .filter_map(|id| Component::member(&self.db, id).ok().flatten())
                .map(|m| format!("- id \"{}\": {}{}", m.id, m.name, m.description.map(|d| format!(". {d}")).unwrap_or_default()))
                .collect();
            let how = match c.mode {
                Mode::Coordinate => {
                    "Split the request among the members whose skills fit, using delegate_task_to_member. Delegate independent parts in the same turn. \
                     Answer directly when no member is needed. Then write one answer yourself: resolve contradictions, and say plainly when a member failed or found nothing."
                }
                Mode::Route => "Choose the one member best suited to the request and hand it over with delegate_task_to_member. That member's answer goes to the user as it is.",
                Mode::Broadcast => "Give the request to all members with delegate_task_to_members, then compare their answers and write one answer yourself.",
            };
            parts.push(format!("You lead a team.\n\n<team_members>\n{}\n</team_members>\n\n{how}", members.join("\n")));
        }
        parts.extend(comp.description.clone().filter(|d| !d.is_empty()));
        parts.push(c.instructions.join());
        if c.knowledge {
            parts.push("Documents have been added for you. Search them with search_knowledge_base before answering questions they may cover, and name the document you used.".into());
        }
        if c.memory {
            let user = ctx.user_id.as_deref().unwrap_or("default");
            let q = Query { filters: vec![("user_id", json!(user))], limit: 50, ..Default::default() };
            let known: Vec<String> = self
                .db
                .list("memory", q)
                .map(|(m, _)| m.iter().map(|m| format!("- {} (id {})", util::str_of(m, "memory"), util::str_of(m, "memory_id"))).collect())
                .unwrap_or_default();
            let known = if known.is_empty() { "(nothing yet)".into() } else { known.join("\n") };
            parts.push(format!("<memories_about_the_user>\n{known}\n</memories_about_the_user>\nWhen the user shares a lasting fact or preference, save it with add_memory."));
        }
        parts.retain(|p| !p.trim().is_empty());
        parts.join("\n\n")
    }

    /// Earlier turns of the session, as plain question and answer. Tool calls are left out: they are
    /// long, and some providers accept them back only in the run that made them.
    fn history(&self, comp: &Component, ctx: &Ctx) -> Vec<Value> {
        let c = comp.llm();
        if !c.add_history_to_context || ctx.parent_run.is_some() {
            return vec![];
        }
        let runs: Vec<Value> = self
            .db
            .session_runs(&ctx.session_id)
            .unwrap_or_default()
            .into_iter()
            .filter(|r| status(r) == "COMPLETED" && r["content"].as_str().is_some_and(|s| !s.is_empty()))
            .collect();
        let mut out = Vec::new();
        for r in runs.iter().skip(runs.len().saturating_sub(c.num_history_runs)) {
            for (role, text) in [("user", &r["input"]["input_content"]), ("assistant", &r["content"])] {
                let mut m = message(role, text.as_str().unwrap_or(""));
                m["from_history"] = json!(true);
                out.push(m);
            }
        }
        out
    }

    /// The model loop: ask, run the tools it calls, and repeat until it answers.
    async fn converse(self: &Arc<Self>, comp: &Component, mut run: Value, ctx: Ctx, span: Span) -> Value {
        let clock = Instant::now();
        let before = run["metrics"]["duration"].as_f64().unwrap_or(0.0);
        let defs = comp.tool_defs(&self.db);
        let model = comp.model();
        let max_turns = comp.llm().max_turns;
        loop {
            let turns = run["_state"]["turns"].as_u64().unwrap_or(0) as usize;
            if turns >= max_turns {
                run["metrics"]["duration"] = json!(before + clock.elapsed().as_secs_f64());
                return self.fail(comp, run, &ctx, &span, format!("Stopped after {max_turns} model calls without a final answer.")).await;
            }
            run["_state"]["turns"] = json!(turns + 1);
            ctx.emit(comp, "ModelRequestStarted", json!({"model": model.id, "model_provider": model.provider}));
            let messages = run["messages"].as_array().cloned().unwrap_or_default();
            let asked = messages.last().map(|m| util::str_of(m, "content").to_owned());
            let call_span = Span::start(&ctx.trace_id, Some(&span.id), format!("{}.invoke", model.provider), "LLM", asked, ctx.ids(comp));
            let turn_clock = Instant::now();
            let mut first: Option<f64> = None;
            let reply = {
                let mut sink = |d: Delta<'_>| {
                    first.get_or_insert_with(|| turn_clock.elapsed().as_secs_f64());
                    let (text, thought) = match d {
                        Delta::Text(t) => (t, ""),
                        Delta::Reasoning(t) => ("", t),
                    };
                    ctx.emit(comp, "RunContent", json!({"content": text, "content_type": "str", "reasoning_content": thought}));
                };
                let ask = self.models.invoke(Request { model: &model, messages: &messages, tools: &defs }, &mut sink);
                tokio::select! {
                    biased;
                    _ = ctx.cancel.cancelled() => None,
                    r = ask => Some(r),
                }
            };
            run["metrics"]["duration"] = json!(before + clock.elapsed().as_secs_f64());
            let reply = match reply {
                None => {
                    call_span.end(&self.db, None, Some("Cancelled"), json!({"model": model.id}));
                    return self.cancelled(comp, run, &ctx, &span).await;
                }
                Some(Err(e)) => {
                    call_span.end(&self.db, None, Some(&e), json!({"model": model.id}));
                    return self.fail(comp, run, &ctx, &span, e).await;
                }
                Some(Ok(r)) => r,
            };
            let u = reply.usage;
            let answered_by = reply.model.clone().unwrap_or_else(|| model.id.clone());
            let shown = if reply.calls.is_empty() {
                reply.text.clone()
            } else {
                reply.calls.iter().map(|c| format!("{}({})", c.name, c.args.as_ref().map(Value::to_string).unwrap_or_default())).collect::<Vec<_>>().join("\n")
            };
            call_span.end(&self.db, Some(&shown), None, json!({"model": answered_by, "input_tokens": u.input, "output_tokens": u.output}));
            add_usage(&mut run, u, &model.id, &model.provider);
            if run["metrics"]["time_to_first_token"].is_null() {
                run["metrics"]["time_to_first_token"] = json!(first.unwrap_or_else(|| turn_clock.elapsed().as_secs_f64()));
            }
            ctx.emit(comp, "ModelRequestCompleted", json!({
                "model": model.id, "model_provider": model.provider, "input_tokens": u.input, "output_tokens": u.output, "total_tokens": u.input + u.output,
                "time_to_first_token": first, "reasoning_tokens": u.reasoning, "cache_read_tokens": u.cache_read, "cache_write_tokens": u.cache_write}));

            let mut m = message("assistant", &reply.text);
            m["provider_data"] = reply.provider_data.clone();
            m["metrics"] = json!({"input_tokens": u.input, "output_tokens": u.output, "total_tokens": u.input + u.output, "duration": turn_clock.elapsed().as_secs_f64()});
            if !reply.reasoning.is_empty() {
                m["reasoning_content"] = json!(reply.reasoning);
                let all = format!("{}{}", util::str_of(&run, "reasoning_content"), reply.reasoning);
                run["reasoning_content"] = json!(all);
            }
            if !reply.calls.is_empty() {
                m["tool_calls"] = reply
                    .calls
                    .iter()
                    .map(|c| json!({"id": c.id, "type": "function", "function": {"name": c.name, "arguments": c.args.as_ref().map(Value::to_string).unwrap_or_else(|_| "{}".into())}}))
                    .collect();
            }
            run["messages"].as_array_mut().expect("messages").push(m);
            run["model_provider_data"] = json!({"id": reply.provider_data["id"]});

            if reply.calls.is_empty() {
                ctx.emit(comp, "RunContentCompleted", json!({}));
                return self.complete(comp, run, &ctx, &span, reply.text).await;
            }
            let stop = self.run_calls(comp, &mut run, &ctx, &span, &defs, reply.calls).await;
            run["metrics"]["duration"] = json!(before + clock.elapsed().as_secs_f64());
            if ctx.cancel.is_cancelled() {
                return self.cancelled(comp, run, &ctx, &span).await;
            }
            if run["_state"]["pending"].as_array().is_some_and(|p| !p.is_empty()) {
                ctx.emit(comp, "RunContentCompleted", json!({}));
                return self.pause(comp, run, &ctx, &span).await;
            }
            if let Some(answer) = stop {
                ctx.emit(comp, "RunContent", json!({"content": answer, "content_type": "str", "reasoning_content": ""}));
                ctx.emit(comp, "RunContentCompleted", json!({}));
                return self.complete(comp, run, &ctx, &span, answer).await;
            }
            self.save(comp, &run);
        }
    }

    /// Runs one turn's tool calls together. Calls that need approval, or whose member runs paused, are
    /// left in `_state.pending`. Returns the final answer when a member's answer is to be used as it is.
    async fn run_calls(self: &Arc<Self>, comp: &Component, run: &mut Value, ctx: &Ctx, span: &Span, defs: &[ToolDef], calls: Vec<ToolCall>) -> Option<String> {
        let mut pending = Vec::new();
        let mut ready = Vec::new();
        for c in calls {
            let def = defs.iter().find(|d| d.name == c.name);
            let args = match (def, c.args) {
                (None, _) => Err(format!("There is no tool named {}", c.name)),
                (Some(_), Err(e)) => Err(e),
                (Some(d), Ok(a)) => models::check_args(&d.parameters, &a).map(|_| a),
            };
            let shown = args.clone().unwrap_or_else(|_| json!({}));
            let mut record = tool_record(&c.id, &c.name, &shown);
            if args.is_ok() && def.is_some_and(|d| d.requires_confirmation) {
                record["requires_confirmation"] = json!(true);
                record["approval_type"] = json!("required");
                pending.push(json!({"tool": record, "children": []}));
            } else {
                ready.push((record, args));
            }
        }
        let results = join_all(ready.into_iter().map(|(record, args)| self.run_one(comp, ctx, span, record, args))).await;
        let mut stop = None;
        for (record, outcome) in results {
            match outcome {
                Outcome::Waiting(children) => pending.push(json!({"tool": record, "children": children})),
                Outcome::Done { text, error, stop: s, .. } => {
                    if s && !error {
                        stop = Some(text.clone());
                    }
                    push_result(run, record, &text, error);
                }
            }
        }
        run["_state"]["pending"] = json!(pending);
        stop
    }

    async fn run_one(self: &Arc<Self>, comp: &Component, ctx: &Ctx, span: &Span, mut record: Value, args: Result<Value, String>) -> (Value, Outcome) {
        let name = util::str_of(&record, "tool_name").to_owned();
        ctx.emit(comp, "ToolCallStarted", json!({"tool": record}));
        let start = util::now_f();
        let tool_span = Span::start(&ctx.trace_id, Some(&span.id), name.clone(), "TOOL", Some(record["tool_args"].to_string()), ctx.ids(comp));
        let outcome = match args {
            Err(e) => Outcome::Done { text: e, error: true, child: None, stop: false },
            Ok(args) if name.starts_with("delegate_task_to_member") => self.delegate(comp, ctx, &tool_span, &args).await,
            Ok(args) => {
                let cx = ToolContext { db: &self.db, workspace: &self.workspace, user_id: ctx.user_id.as_deref().unwrap_or("default") };
                let result = tokio::select! {
                    r = tools::run(&name, &args, &cx) => r,
                    _ = ctx.cancel.cancelled() => Err("Cancelled".into()),
                };
                let error = result.is_err();
                Outcome::Done { text: result.unwrap_or_else(|e| e), error, child: None, stop: false }
            }
        };
        let end = util::now_f();
        match &outcome {
            Outcome::Waiting(_) => tool_span.end(&self.db, Some("Waiting for approval"), None, Value::Null),
            Outcome::Done { text, error, child, .. } => {
                tool_span.end(&self.db, Some(text), error.then_some(text.as_str()), Value::Null);
                record["tool_call_error"] = json!(error);
                record["result"] = json!(text);
                record["child_run_id"] = json!(child);
                record["metrics"] = json!({"start_time": start, "end_time": end, "duration": end - start});
                let args: Vec<String> = record["tool_args"].as_object().into_iter().flatten().map(|(k, v)| format!("{k}={}", util::clip(&v.to_string(), 80))).collect();
                let note = format!("{name}({}) completed in {:.4}s. ", args.join(", "), end - start);
                ctx.emit(comp, "ToolCallCompleted", json!({"content": note, "tool": record}));
            }
        }
        (record, outcome)
    }

    async fn delegate(self: &Arc<Self>, team: &Component, ctx: &Ctx, span: &Span, args: &Value) -> Outcome {
        let fail = |text: String| Outcome::Done { text, error: true, child: None, stop: false };
        if ctx.depth + 1 >= MAX_DEPTH {
            return fail("Teams are nested too deeply".into());
        }
        let c = team.llm();
        let task = util::str_of(args, "task").to_owned();
        let ids: Vec<String> = match args["member_id"].as_str() {
            Some(id) if c.members.iter().any(|m| m == id) => vec![id.to_owned()],
            Some(id) => return fail(format!("{id} is not a member of this team")),
            None => c.members.clone(),
        };
        let mut runs = Vec::new();
        for id in &ids {
            match Component::member(&self.db, id) {
                Ok(Some(m)) => runs.push(self.execute(m, task.clone(), ctx.child(&span.id, ctx.extra.clone()))),
                _ => return fail(format!("Member {id} no longer exists")),
            }
        }
        let done = join_all(runs).await;
        let children: Vec<String> = done.iter().map(|r| util::str_of(r, "run_id").to_owned()).collect();
        if done.iter().any(|r| status(r) == "PAUSED") {
            return Outcome::Waiting(children);
        }
        gather(&done, c.mode)
    }

    // ---- how a run ends ---------------------------------------------------------------------

    async fn complete(&self, comp: &Component, mut run: Value, ctx: &Ctx, span: &Span, content: String) -> Value {
        run["status"] = json!("COMPLETED");
        run["content"] = json!(content);
        self.save(comp, &run);
        span.end(&self.db, Some(&content), None, Value::Null);
        goals::run_changed(&self.db, ctx.task_id.as_deref(), &run);
        let mut fields = json!({"content": content, "content_type": "str", "metrics": run["metrics"]});
        if comp.kind == Kind::Workflow {
            fields["metadata"] = json!({});
            fields["step_results"] = run["step_results"].clone();
            fields["step_executor_runs"] = public(&self.db, &run)["step_executor_runs"].clone();
        } else {
            fields["model_provider_data"] = run["model_provider_data"].clone();
            fields["session_state"] = json!({});
        }
        ctx.emit(comp, "RunCompleted", fields);
        run
    }

    async fn fail(&self, comp: &Component, mut run: Value, ctx: &Ctx, span: &Span, error: String) -> Value {
        run["status"] = json!("ERROR");
        run["content"] = json!(error);
        self.save(comp, &run);
        span.end(&self.db, None, Some(&error), Value::Null);
        goals::run_changed(&self.db, ctx.task_id.as_deref(), &run);
        ctx.emit(comp, "RunError", json!({"content": error}));
        run
    }

    async fn cancelled(&self, comp: &Component, mut run: Value, ctx: &Ctx, span: &Span) -> Value {
        run["status"] = json!("CANCELLED");
        run["content"] = json!("Run cancelled");
        self.save(comp, &run);
        span.end(&self.db, None, Some("Cancelled"), Value::Null);
        goals::run_changed(&self.db, ctx.task_id.as_deref(), &run);
        ctx.emit(comp, "RunCancelled", json!({"reason": "Run cancelled"}));
        run
    }

    async fn pause(&self, comp: &Component, mut run: Value, ctx: &Ctx, span: &Span) -> Value {
        run["status"] = json!("PAUSED");
        run["content"] = json!(PAUSED_TEXT);
        let pending = run["_state"]["pending"].as_array().cloned().unwrap_or_default();
        let own: Vec<Value> = pending.iter().filter(|p| p["children"].as_array().is_none_or(Vec::is_empty)).map(|p| p["tool"].clone()).collect();
        if !own.is_empty() {
            let id = util::new_id();
            let t = util::now();
            let kind = comp.kind.as_str();
            let mut doc = json!({
                "id": id, "run_id": ctx.run_id, "session_id": ctx.session_id, "status": "pending", "source_type": kind, "approval_type": "required",
                "pause_type": "confirmation", "tool_name": own[0]["tool_name"], "tool_args": own[0]["tool_args"], "expires_at": null,
                "agent_id": null, "team_id": null, "workflow_id": null, "user_id": ctx.user_id, "schedule_id": null, "schedule_run_id": null,
                "source_name": comp.name, "requirements": own.iter().map(|t| json!({"id": util::new_id(), "tool_execution": t})).collect::<Vec<_>>(),
                "context": {"tool_names": own.iter().map(|t| t["tool_name"].clone()).collect::<Vec<_>>(), "source_name": comp.name},
                "resolution_data": null, "resolved_by": null, "resolved_at": null, "created_at": t, "updated_at": t, "run_status": "PAUSED",
            });
            doc[format!("{kind}_id")] = json!(comp.id);
            if let Err(e) = self.db.put("approval", &id, &doc) {
                return self.fail(comp, run, ctx, span, format!("Could not record the approval: {e}")).await;
            }
        }
        // What waits is shown beside what already ran.
        run["_state"]["ran"] = run["tools"].clone();
        if let Some(t) = run["tools"].as_array_mut() {
            t.extend(own.iter().cloned());
        }
        self.save(comp, &run);
        span.end(&self.db, Some("Waiting for approval"), None, Value::Null);
        goals::run_changed(&self.db, ctx.task_id.as_deref(), &run);
        ctx.emit(comp, "RunPaused", json!({"content": PAUSED_TEXT, "tools": own}));
        run
    }

    // ---- continuing and cancelling ----------------------------------------------------------

    fn component_of(&self, run_id: &str) -> Result<Component, ApiError> {
        let row = self.db.run_row(run_id)?.ok_or_else(|| ApiError::not_found("Run"))?;
        let kind = Kind::parse(util::str_of(&row, "kind")).ok_or_else(|| ApiError::not_found("Run"))?;
        Component::require(&self.db, kind, util::str_of(&row, "component_id"))
    }

    /// Takes a paused run, so that only one caller continues it. `check` says from the run's state
    /// whether it can go on. This holds the lock that `stop` uses, so that a run which is to be stopped
    /// is found either waiting or with its token.
    fn take<T>(&self, id: &str, token: &CancellationToken, check: impl FnOnce(&Value) -> Result<T, ApiError>) -> Result<(Value, T), ApiError> {
        let mut running = self.running.lock().unwrap();
        let run = self.db.run(id)?.ok_or_else(|| ApiError::not_found("Run"))?;
        if status(&run) != "PAUSED" {
            return Err(ApiError::conflict(format!("Run {id} is not paused (status {})", status(&run))));
        }
        let checked = check(&run)?;
        if !self.db.claim_run(id, "PAUSED", "RUNNING")? {
            return Err(ApiError::conflict(format!("Run {id} is already continuing")));
        }
        running.insert(id.into(), token.clone());
        Ok((run, checked))
    }

    /// Matches a person's answers with the calls that wait. Calls without an answer follow the run's
    /// approval if it was resolved. Also returns the approval, if these answers resolve it.
    fn decide(&self, run: &Value, answers: &Decisions) -> Result<(Option<Value>, Decisions), ApiError> {
        let q = Query { filters: vec![("run_id", run["run_id"].clone())], limit: 1, ..Default::default() };
        let approval = self.db.list("approval", q)?.0.pop();
        let ruling = approval.as_ref().map_or("", |a| util::str_of(a, "status")).to_owned();
        let mut decisions = Decisions::new();
        for p in run["_state"]["pending"].as_array().into_iter().flatten() {
            if p["children"].as_array().is_some_and(|c| !c.is_empty()) {
                continue;
            }
            let id = util::str_of(&p["tool"], "tool_call_id").to_owned();
            let own = answers.get(&id).cloned();
            let decision = match ruling.as_str() {
                "rejected" => (false, own.and_then(|o| o.1)),
                "approved" => own.unwrap_or((true, None)),
                _ => own.ok_or_else(|| ApiError::conflict("This run is waiting for approval. Approve or reject it first."))?,
            };
            decisions.insert(id, decision);
        }
        if decisions.is_empty() {
            return Err(ApiError::conflict("This run is waiting for a member's run. Approve that run instead."));
        }
        Ok((approval.filter(|_| ruling == "pending"), decisions))
    }

    /// Continues a paused run with the person's answers.
    pub fn resume(self: &Arc<Self>, run_id: &str, answers: Decisions) -> Result<Started, ApiError> {
        let comp = self.component_of(run_id)?;
        let token = CancellationToken::new();
        let (run, (approval, decisions)) = self.take(run_id, &token, |run| self.decide(run, &answers))?;
        if let Some(a) = approval {
            let status = if decisions.values().any(|d| d.0) { "approved" } else { "rejected" };
            self.close_approval(&a, status);
        }
        let (tx, events) = mpsc::unbounded_channel();
        let (done_tx, done) = oneshot::channel();
        let engine = self.clone();
        let (id, session_id) = (run_id.to_owned(), util::str_of(&run, "session_id").to_owned());
        let started = Started { run_id: id.clone(), session_id, events, done };
        tokio::spawn(async move {
            let run = engine.carry_on(&comp, run, decisions, tx.clone(), token.clone()).await;
            let run = engine.settle(&comp, run, &tx, &token).await;
            engine.untrack(&id);
            // The caller asked about this run; its parents continue on the same event stream.
            let parent = util::opt_str(&run, "parent_run_id").filter(|_| terminal(status(&run)));
            let _ = done_tx.send(run);
            if let Some(parent) = parent {
                engine.wake(parent, tx).await;
            }
        });
        Ok(started)
    }

    fn close_approval(&self, approval: &Value, status: &str) {
        let closed = self.db.update::<ApiError>("approval", util::str_of(approval, "id"), |d| {
            d["status"] = json!(status);
            d["resolved_at"] = json!(util::now());
            Ok(())
        });
        if let Err(e) = closed {
            tracing::error!("could not mark an approval as {status}: {}", e.text());
        }
    }

    /// Passes if a paused run waits only on member runs and all of them have ended.
    fn waited(&self, comp: &Component, run: &Value) -> Result<(), ApiError> {
        let still = || ApiError::conflict("This run is still waiting");
        let s = &run["_state"];
        let mut members: Vec<&Value> = Vec::new();
        if comp.kind == Kind::Workflow {
            members.extend(s["waiting"].as_object().into_iter().flatten().map(|(_, id)| id));
        } else {
            for p in s["pending"].as_array().into_iter().flatten() {
                // A call of its own is continued by the answer to its approval.
                members.extend(p["children"].as_array().filter(|c| !c.is_empty()).ok_or_else(still)?);
            }
        }
        for id in &members {
            if self.db.run_row(id.as_str().unwrap_or(""))?.is_some_and(|r| !terminal(status(&r))) {
                return Err(still());
            }
        }
        if members.is_empty() { Err(still()) } else { Ok(()) }
    }

    /// Continues a run that paused when the runs it waits on had already ended. An approval can be given,
    /// and that member can finish, while other members are still at work; nothing else would notice.
    async fn settle(self: &Arc<Self>, comp: &Component, mut run: Value, events: &Events, token: &CancellationToken) -> Value {
        let id = util::str_of(&run, "run_id").to_owned();
        while status(&run) == "PAUSED" {
            if token.is_cancelled() {
                // It was stopped in the moment before it paused.
                let _ = self.cancel(&id);
                return self.db.run(&id).ok().flatten().unwrap_or(run);
            }
            let Ok((paused, ())) = self.take(&id, token, |run| self.waited(comp, run)) else { break };
            run = self.carry_on(comp, paused, Decisions::new(), events.clone(), token.clone()).await;
            self.untrack(&id);
        }
        run
    }

    /// Continues a run whose members have all ended, and then the runs that wait on it.
    fn wake(self: Arc<Self>, id: String, events: Events) -> BoxFuture<'static, ()> {
        Box::pin(async move {
            let token = CancellationToken::new();
            let Ok(comp) = self.component_of(&id) else { return };
            let Ok((run, ())) = self.take(&id, &token, |run| self.waited(&comp, run)) else { return };
            let run = self.carry_on(&comp, run, Decisions::new(), events.clone(), token.clone()).await;
            let run = self.settle(&comp, run, &events, &token).await;
            self.untrack(&id);
            if terminal(status(&run))
                && let Some(parent) = util::opt_str(&run, "parent_run_id")
            {
                self.wake(parent, events).await;
            }
        })
    }

    /// Continues, after a restart, the runs whose members had ended or were interrupted.
    pub fn wake_all(self: &Arc<Self>) -> Result<(), ApiError> {
        for r in self.db.rows("SELECT id FROM runs WHERE status='PAUSED'", &[])? {
            tokio::spawn(self.clone().wake(util::str_of(&r, "id").to_owned(), mpsc::unbounded_channel().0));
        }
        Ok(())
    }

    async fn carry_on(self: &Arc<Self>, comp: &Component, mut run: Value, decisions: Decisions, events: Events, token: CancellationToken) -> Value {
        let ctx = Ctx::restore(&run, events, token);
        let s = run["_state"].clone();
        let kind = match comp.kind {
            Kind::Agent => "AGENT",
            Kind::Team => "TEAM",
            Kind::Workflow => "WORKFLOW",
        };
        let input = run["input"]["input_content"].as_str().or(run["input"].as_str()).map(str::to_owned);
        let span = Span::start(&ctx.trace_id, ctx.parent_span.as_deref(), format!("{}.run", comp.name), kind, input, ctx.ids(comp))
            .resumed(util::str_of(&s, "span_id"), s["span_start"].as_f64().unwrap_or(0.0));
        run["status"] = json!("RUNNING");
        run["content"] = Value::Null;
        goals::run_changed(&self.db, ctx.task_id.as_deref(), &run);
        ctx.emit(comp, "RunContinued", json!({}));
        if comp.kind == Kind::Workflow {
            return self.workflow(comp, run, ctx, span).await;
        }
        run["tools"] = s["ran"].clone();
        let pending = s["pending"].as_array().cloned().unwrap_or_default();
        run["_state"]["pending"] = json!([]);
        self.save(comp, &run);
        let mut still = Vec::new();
        let mut stop = None;
        for p in pending {
            let mut record = p["tool"].clone();
            let children: Vec<String> = p["children"].as_array().into_iter().flatten().filter_map(|v| v.as_str().map(str::to_owned)).collect();
            if !children.is_empty() {
                let runs: Vec<Value> = children.iter().filter_map(|id| self.db.run(id).ok().flatten()).collect();
                if runs.iter().any(|r| !terminal(status(r))) {
                    still.push(p);
                    continue;
                }
                if let Outcome::Done { text, error, child, stop: s } = gather(&runs, comp.llm().mode) {
                    record["tool_call_error"] = json!(error);
                    record["result"] = json!(text);
                    record["child_run_id"] = json!(child);
                    ctx.emit(comp, "ToolCallCompleted", json!({"content": "", "tool": record}));
                    if s && !error {
                        stop = Some(text.clone());
                    }
                    push_result(&mut run, record, &text, error);
                }
                continue;
            }
            let (ok, note) = decisions.get(util::str_of(&record, "tool_call_id")).cloned().unwrap_or((false, None));
            record["confirmed"] = json!(ok);
            record["confirmation_note"] = json!(note);
            if ok {
                record["requires_confirmation"] = json!(false);
                let args = record["tool_args"].clone();
                if let (record, Outcome::Done { text, error, .. }) = self.run_one(comp, &ctx, &span, record, Ok(args)).await {
                    push_result(&mut run, record, &text, error);
                }
            } else {
                let text = format!("The user did not approve this call.{}", note.map(|n| format!(" They said: {n}")).unwrap_or_default());
                record["tool_call_error"] = json!(true);
                record["result"] = json!(text);
                push_result(&mut run, record, &text, true);
            }
        }
        run["_state"]["pending"] = json!(still);
        if !still.is_empty() {
            return self.pause(comp, run, &ctx, &span).await;
        }
        if let Some(answer) = stop {
            return self.complete(comp, run, &ctx, &span, answer).await;
        }
        self.converse(comp, run, ctx, span).await
    }

    /// Stops a run, whether it works or waits, together with the runs it belongs to.
    pub fn cancel(&self, run_id: &str) -> Result<(), ApiError> {
        let mut root = self.db.run_row(run_id)?.ok_or_else(|| ApiError::not_found("Run"))?;
        while let Some(parent) = util::opt_str(&root, "parent_run_id") {
            match self.db.run_row(&parent)? {
                Some(p) => root = p,
                None => break,
            }
        }
        self.stop(util::str_of(&root, "id"))
    }

    /// Stops one run and all runs under it. A run that works ends itself when its token is cancelled.
    fn stop(&self, id: &str) -> Result<(), ApiError> {
        let waited = {
            let running = self.running.lock().unwrap();
            if let Some(token) = running.get(id) {
                token.cancel();
            }
            self.db.claim_run(id, "PAUSED", "CANCELLED")?
        };
        if waited {
            self.db.exec("UPDATE runs SET data=json_set(data,'$.content','Run cancelled') WHERE id=?1", &[json!(id)])?;
            for a in self.db.list("approval", Query { filters: vec![("run_id", json!(id)), ("status", json!("pending"))], ..Default::default() })?.0 {
                self.close_approval(&a, "cancelled");
            }
            if let Some(run) = self.db.run(id)? {
                goals::run_changed(&self.db, util::opt_str(&run["_state"], "task_id").as_deref(), &run);
            }
        }
        self.stop_members(id)
    }

    fn stop_members(&self, id: &str) -> Result<(), ApiError> {
        for r in self.db.rows("SELECT id FROM runs WHERE parent_run_id=?1", &[json!(id)])? {
            self.stop(util::str_of(&r, "id"))?;
        }
        Ok(())
    }

    // ---- workflows --------------------------------------------------------------------------

    /// Walks the steps in order. Each finished step is stored under its position, so after a pause the
    /// same walk skips what is done and reaches the step that waited.
    async fn workflow(self: &Arc<Self>, comp: &Component, mut run: Value, ctx: Ctx, span: Span) -> Value {
        let Config::Workflow(config) = &comp.config else { unreachable!("not a workflow") };
        let clock = Instant::now();
        let before = run["metrics"]["duration"].as_f64().unwrap_or(0.0);
        let as_map = |v: &Value| v.as_object().cloned().unwrap_or_default();
        let walk = Walk {
            engine: self,
            comp,
            ctx: &ctx,
            span: &span,
            done: Mutex::new(as_map(&run["_state"]["done"])),
            waiting: Mutex::new(as_map(&run["_state"]["waiting"])),
            order: Mutex::new(run["step_results"].as_array().cloned().unwrap_or_default()),
        };
        let input = util::str_of(&run, "input").to_owned();
        let result = walk.sequence(&config.steps, input, String::new()).await;
        let (done, waiting, order) = (walk.done.into_inner().unwrap(), walk.waiting.into_inner().unwrap(), walk.order.into_inner().unwrap());
        run["_state"]["done"] = Value::Object(done);
        run["_state"]["waiting"] = Value::Object(waiting);
        let steps: Map<String, Value> = order
            .iter()
            .map(|r| (util::str_of(r, "step_name").to_owned(), json!({"step_name": r["step_name"], "executor_type": r["executor_type"], "executor_name": r["executor_name"], "metrics": r["metrics"]})))
            .collect();
        run["step_results"] = json!(order);
        run["metrics"] = json!({"steps": steps, "duration": before + clock.elapsed().as_secs_f64()});
        match result {
            Ok(Some(text)) => self.complete(comp, run, &ctx, &span, text).await,
            Ok(None) => self.pause(comp, run, &ctx, &span).await,
            Err(_) if ctx.cancel.is_cancelled() => self.cancelled(comp, run, &ctx, &span).await,
            Err(e) => {
                // A step that ran beside the failed one may still wait, but nothing will use its answer.
                if let Err(e) = self.stop_members(&ctx.run_id) {
                    tracing::warn!("could not stop the other steps: {}", e.text());
                }
                self.fail(comp, run, &ctx, &span, e).await
            }
        }
    }
}

struct Walk<'a> {
    engine: &'a Arc<Engine>,
    comp: &'a Component,
    ctx: &'a Ctx,
    span: &'a Span,
    done: Mutex<Map<String, Value>>,
    waiting: Mutex<Map<String, Value>>,
    order: Mutex<Vec<Value>>,
}

/// `Ok(None)` means that the step waits for approval.
type Flow = Result<Option<String>, String>;

impl Walk<'_> {
    fn sequence<'b>(&'b self, steps: &'b [Step], input: String, path: String) -> BoxFuture<'b, Flow> {
        Box::pin(async move {
            let mut text = input;
            for (i, step) in steps.iter().enumerate() {
                if self.ctx.cancel.is_cancelled() {
                    return Err("Run cancelled".into());
                }
                match self.step(step, text, format!("{path}/{i}"), i).await? {
                    Some(t) => text = t,
                    None => return Ok(None),
                }
            }
            Ok(Some(text))
        })
    }

    /// Runs a step, or returns what it gave if it finished before a pause.
    async fn step(&self, step: &Step, input: String, path: String, index: usize) -> Flow {
        if let Some(r) = self.done.lock().unwrap().get(&path) {
            return Ok(Some(util::str_of(r, "content").to_owned()));
        }
        let text = self.enter(step, input, &path, index).await?;
        if let Some(t) = &text {
            self.done.lock().unwrap().insert(path, json!({"content": t}));
        }
        Ok(text)
    }

    async fn enter(&self, step: &Step, input: String, path: &str, index: usize) -> Flow {
        let emit = |name: &str, fields: Value| self.ctx.emit(self.comp, name, fields);
        // A group of steps that was left half done by a pause has already said that it started.
        let inside = format!("{path}/");
        let begun = [&self.done, &self.waiting].iter().any(|m| m.lock().unwrap().keys().any(|k| k.starts_with(&inside)));
        let announce = |name: &str, fields: Value| {
            if !begun {
                emit(name, fields);
            }
        };
        match step {
            Step::Step { name, agent, team, prompt } => {
                let (kind, id) = match (agent, team) {
                    (Some(a), _) => (Kind::Agent, a),
                    (None, Some(t)) => (Kind::Team, t),
                    _ => return Err(format!("Step {name} has no agent or team")),
                };
                let waiting = self.waiting.lock().unwrap().get(path).and_then(Value::as_str).map(str::to_owned);
                let run = match waiting {
                    Some(id) => self.engine.db.run(&id).ok().flatten().ok_or("The run this step waited for is gone")?,
                    None => {
                        let member = Component::load(&self.engine.db, kind, id).map_err(|e| e.text())?.ok_or_else(|| format!("Step {name}: {id} no longer exists"))?;
                        let step_id = util::new_id();
                        emit("StepStarted", json!({"step_id": step_id, "step_name": name, "step_index": index}));
                        let extra = json!({"workflow_id": self.comp.id, "workflow_run_id": self.ctx.run_id, "step_id": step_id, "step_name": name, "step_index": index});
                        let text = match prompt.as_deref().filter(|p| !p.trim().is_empty()) {
                            Some(p) => format!("{p}\n\n{input}"),
                            None => input,
                        };
                        let mut child = self.ctx.child(&self.span.id, extra);
                        child.depth = 0;
                        self.engine.execute(member, text, child).await
                    }
                };
                let run_id = util::str_of(&run, "run_id").to_owned();
                if !terminal(status(&run)) {
                    self.waiting.lock().unwrap().insert(path.into(), json!(run_id));
                    return Ok(None);
                }
                self.waiting.lock().unwrap().remove(path);
                // Read from the run, so that a step which waited ends under the id it started with.
                let step_id = &run["_state"]["extra"]["step_id"];
                let ok = status(&run) == "COMPLETED";
                let content = util::str_of(&run, "content").to_owned();
                let result = json!({
                    "content": content, "step_name": name, "step_id": step_id, "step_type": "Step", "executor_type": kind.as_str(),
                    "executor_name": run[format!("{}_name", kind.as_str())], "step_run_id": run_id, "images": null, "videos": null, "audio": null,
                    "files": null, "metrics": run["metrics"], "success": ok, "error": (!ok).then_some(&content), "stop": false, "is_paused": false,
                });
                self.order.lock().unwrap().push(result.clone());
                emit("StepCompleted", json!({"step_id": step_id, "step_name": name, "step_index": index, "content": content, "step_response": result}));
                if !ok {
                    return Err(format!("Step {name} failed: {content}"));
                }
                Ok(Some(content))
            }
            Step::Parallel { name, steps } => {
                announce("ParallelExecutionStarted", json!({"step_name": name, "step_index": index, "parallel_step_count": steps.len()}));
                let all = join_all(steps.iter().enumerate().map(|(i, s)| {
                    let one = std::slice::from_ref(s);
                    self.sequence(one, input.clone(), format!("{path}/p{i}"))
                }))
                .await;
                let mut parts = Vec::new();
                let mut paused = false;
                for (s, r) in steps.iter().zip(all) {
                    match r? {
                        Some(t) => parts.push(format!("## {}\n{t}", s.name())),
                        None => paused = true,
                    }
                }
                if paused {
                    return Ok(None);
                }
                emit("ParallelExecutionCompleted", json!({"step_name": name, "step_index": index}));
                Ok(Some(parts.join("\n\n")))
            }
            Step::Condition { name, contains, steps } => {
                let met = input.to_lowercase().contains(&contains.to_lowercase());
                announce("ConditionExecutionStarted", json!({"step_name": name, "step_index": index, "condition_result": met}));
                if !met {
                    return Ok(Some(input));
                }
                self.sequence(steps, input, format!("{path}/c")).await
            }
            Step::Loop { name, steps, max_iterations, until } => {
                announce("LoopExecutionStarted", json!({"step_name": name, "step_index": index, "max_iterations": max_iterations}));
                let mut text = input;
                for i in 0..*max_iterations {
                    match self.sequence(steps, text, format!("{path}/l{i}")).await? {
                        Some(t) => text = t,
                        None => return Ok(None),
                    }
                    if until.as_deref().is_some_and(|u| !u.is_empty() && text.to_lowercase().contains(&u.to_lowercase())) {
                        break;
                    }
                }
                emit("LoopExecutionCompleted", json!({"step_name": name, "step_index": index}));
                Ok(Some(text))
            }
        }
    }
}

/// Adds a finished call to the run's tools, and its result to the conversation.
fn push_result(run: &mut Value, record: Value, text: &str, error: bool) {
    let mut m = message("tool", text);
    m["tool_call_id"] = record["tool_call_id"].clone();
    m["tool_name"] = record["tool_name"].clone();
    m["tool_args"] = record["tool_args"].clone();
    m["tool_call_error"] = json!(error);
    run["messages"].as_array_mut().expect("messages").push(m);
    if !run["tools"].is_array() {
        run["tools"] = json!([]);
    }
    run["tools"].as_array_mut().expect("tools").push(record);
}

/// Turns finished member runs into one tool result.
fn gather(runs: &[Value], mode: Mode) -> Outcome {
    let name = |r: &Value| util::opt_str(r, "agent_name").or_else(|| util::opt_str(r, "team_name")).unwrap_or_default();
    let text = |r: &Value| {
        let content = util::str_of(r, "content");
        if status(r) == "COMPLETED" { content.to_owned() } else { format!("This member failed: {content}") }
    };
    match runs {
        [] => Outcome::Done { text: "The member's run is gone".into(), error: true, child: None, stop: false },
        [one] => Outcome::Done {
            text: text(one),
            error: status(one) != "COMPLETED",
            child: util::opt_str(one, "run_id"),
            stop: mode == Mode::Route,
        },
        many => Outcome::Done {
            text: many.iter().map(|r| format!("## {}\n{}", name(r), text(r))).collect::<Vec<_>>().join("\n\n"),
            error: many.iter().all(|r| status(r) != "COMPLETED"),
            child: None,
            stop: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::save_new;

    /// An engine with a workflow that runs two agents of the demo model side by side. Asked to write a
    /// file, `writer` waits for approval at once, while `talker` repeats the long question word by word.
    fn engine() -> (Arc<Engine>, PathBuf) {
        let dir = std::env::temp_dir().join(util::new_id());
        std::fs::create_dir_all(&dir).unwrap();
        let db = Arc::new(Db::memory());
        let model = json!({"provider": models::demo::PROVIDER, "id": models::demo::MODEL});
        let step = |id: &str| json!({"type": "Step", "name": id, "agent": id});
        for (id, kind, config) in [
            ("writer", "agent", json!({"model": model, "tools": ["files"]})),
            ("talker", "agent", json!({"model": model})),
            ("both", "workflow", json!({"steps": [{"type": "Parallel", "name": "p", "steps": [step("writer"), step("talker")]}]})),
        ] {
            save_new(&db, &json!({"component_id": id, "name": id, "component_type": kind, "config": config})).unwrap();
        }
        (Arc::new(Engine::new(db, dir.clone())), dir)
    }

    fn question() -> String {
        format!("write a file{}", " now".repeat(60))
    }

    async fn first_approval(engine: &Engine) -> Value {
        for _ in 0..500 {
            if let Some(a) = engine.db.all("approval").unwrap().pop() {
                return a;
            }
            tokio::time::sleep(std::time::Duration::from_millis(2)).await;
        }
        panic!("nothing asked for approval");
    }

    #[tokio::test]
    async fn an_approval_given_while_others_work_does_not_strand_the_run() {
        let (engine, dir) = engine();
        let started = engine.start(Kind::Workflow, "both", question(), RunOptions::default()).unwrap();
        let approval = first_approval(&engine).await;
        let call = util::str_of(&approval["requirements"][0]["tool_execution"], "tool_call_id").to_owned();
        let resumed = engine.resume(util::str_of(&approval, "run_id"), Decisions::from([(call, (true, None))])).unwrap();
        assert_eq!(status(&resumed.done.await.unwrap()), "COMPLETED");
        assert_eq!(engine.db.run_row(&started.run_id).unwrap().unwrap()["status"], "RUNNING", "the other step should still be at work");
        let run = tokio::time::timeout(std::time::Duration::from_secs(20), started.done).await.unwrap().unwrap();
        assert_eq!(status(&run), "COMPLETED");
        assert_eq!(run["step_results"].as_array().unwrap().len(), 2);
        assert!(engine.running.lock().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn stopping_a_waiting_run_closes_its_approval() {
        let (engine, dir) = engine();
        let started = engine.start(Kind::Workflow, "both", question(), RunOptions::default()).unwrap();
        let run = started.done.await.unwrap();
        assert_eq!(status(&run), "PAUSED");
        let approval = first_approval(&engine).await;
        engine.cancel(util::str_of(&approval, "run_id")).unwrap();
        for id in [&started.run_id, util::str_of(&approval, "run_id")] {
            let run = engine.db.run(id).unwrap().unwrap();
            assert_eq!((status(&run), util::str_of(&run, "content")), ("CANCELLED", "Run cancelled"));
        }
        assert_eq!(first_approval(&engine).await["status"], "cancelled");
        assert!(engine.resume(util::str_of(&approval, "run_id"), Decisions::new()).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
