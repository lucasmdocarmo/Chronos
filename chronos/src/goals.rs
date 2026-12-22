//! Goals and their tasks: the board where work is proposed, accepted, run and reviewed.
//!
//! A task moves backlog → ready → in_progress → in_review → done. Only starting a run puts it in
//! progress, and only a person marks it done.
use crate::{
    config::{Component, Kind},
    db::{Db, Query},
    engine::{Engine, RunOptions, Started},
    error::ApiError,
    util::{self, now},
};
use serde_json::{Value, json};
use std::sync::Arc;

pub const STATUSES: [&str; 6] = ["backlog", "ready", "in_progress", "in_review", "done", "cancelled"];

fn check_fields(body: &Value, allowed: &[&str]) -> Result<(), ApiError> {
    let map = body.as_object().ok_or_else(|| ApiError::invalid("The body must be a JSON object"))?;
    match map.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(ApiError::invalid(format!("Unknown field: {k}"))),
        None => Ok(()),
    }
}

fn check_text(body: &Value, field: &str, required: bool) -> Result<(), ApiError> {
    match body.get(field) {
        None if required => Err(ApiError::missing(field, body.clone())),
        None | Some(Value::Null) if !required => Ok(()),
        Some(Value::String(s)) if !required || !s.trim().is_empty() => Ok(()),
        _ => Err(ApiError::invalid(format!("{field} must be {}text", if required { "non-empty " } else { "" }))),
    }
}

// ---- goals ----------------------------------------------------------------------------------

pub fn create_goal(db: &Db, body: &Value) -> Result<Value, ApiError> {
    check_fields(body, &["name", "objective", "metadata"])?;
    check_text(body, "name", true)?;
    check_text(body, "objective", false)?;
    let id = util::new_id();
    let doc = json!({"id": id, "name": body["name"], "objective": body["objective"], "user_id": null,
        "metadata": if body["metadata"].is_object() { body["metadata"].clone() } else { json!({}) },
        "created_at": now(), "updated_at": null, "deleted_at": null});
    db.put("goal", &id, &doc)?;
    with_counts(db, doc)
}

fn with_counts(db: &Db, mut goal: Value) -> Result<Value, ApiError> {
    let mut tasks = json!({});
    for s in STATUSES {
        let q = Query { filters: vec![("goal_id", goal["id"].clone()), ("status", json!(s)), ("deleted_at", Value::Null)], limit: 1, ..Default::default() };
        tasks[s] = json!(db.list("task", q)?.1);
    }
    goal["counts"] = json!({"tasks": tasks, "projects": 0, "routines": 0, "sources": 0, "findings": 0});
    Ok(goal)
}

pub fn goal(db: &Db, id: &str) -> Result<Value, ApiError> {
    let doc = db.get("goal", id)?.filter(|g| g["deleted_at"].is_null()).ok_or_else(|| ApiError::not_found("Goal"))?;
    with_counts(db, doc)
}

pub fn goals(db: &Db, page: i64, limit: i64) -> Result<Value, ApiError> {
    let q = Query { filters: vec![("deleted_at", Value::Null)], limit, offset: (page - 1) * limit, ..Default::default() };
    let (rows, total) = db.list("goal", q)?;
    let rows = rows.into_iter().map(|g| with_counts(db, g)).collect::<Result<Vec<_>, _>>()?;
    Ok(util::page(rows, total, page, limit))
}

pub fn update_goal(db: &Db, id: &str, body: &Value) -> Result<Value, ApiError> {
    check_fields(body, &["name", "objective", "metadata"])?;
    check_text(body, "name", body.get("name").is_some())?;
    check_text(body, "objective", false)?;
    goal(db, id)?;
    db.update::<ApiError>("goal", id, |g| {
        for (k, v) in body.as_object().into_iter().flatten() {
            g[k] = v.clone();
        }
        g["updated_at"] = json!(now());
        Ok(())
    })?;
    goal(db, id)
}

pub fn delete_goal(db: &Db, id: &str) -> Result<(), ApiError> {
    let g = goal(db, id)?;
    let open = |s: &str| g["counts"]["tasks"][s].as_i64().unwrap_or(0);
    let left = open("backlog") + open("ready") + open("in_progress") + open("in_review");
    if left > 0 {
        return Err(ApiError::conflict(format!("This goal still has {left} open task(s). Finish, cancel or delete them first.")));
    }
    db.update::<ApiError>("goal", id, |g| {
        g["deleted_at"] = json!(now());
        Ok(())
    })?;
    Ok(())
}

/// What an agent sees of the board.
pub fn outline(db: &Db) -> Result<String, ApiError> {
    let (rows, _) = db.list("goal", Query { filters: vec![("deleted_at", Value::Null)], limit: 50, ..Default::default() })?;
    let mut out = Vec::new();
    for g in rows {
        let (tasks, _) = db.list("task", Query { filters: vec![("goal_id", g["id"].clone()), ("deleted_at", Value::Null)], limit: 50, ..Default::default() })?;
        let open: Vec<Value> = tasks
            .iter()
            .filter(|t| !matches!(util::str_of(t, "status"), "done" | "cancelled"))
            .map(|t| json!({"title": t["title"], "status": t["status"]}))
            .collect();
        out.push(json!({"id": g["id"], "name": g["name"], "objective": g["objective"], "open_tasks": open}));
    }
    Ok(json!(out).to_string())
}

// ---- tasks ----------------------------------------------------------------------------------

fn executor(db: &Db, kind: &Value, id: &Value) -> Result<Option<(Kind, String)>, ApiError> {
    match (kind.as_str(), id.as_str()) {
        (None, None) => Ok(None),
        (Some(k), Some(i)) => {
            let kind = Kind::parse(k).ok_or_else(|| ApiError::invalid("executor_type must be agent, team or workflow"))?;
            Component::require(db, kind, i)?;
            Ok(Some((kind, i.to_owned())))
        }
        _ => Err(ApiError::invalid("Give executor_type and executor_id together")),
    }
}

pub fn create_task(db: &Db, body: &Value, origin: &str) -> Result<Value, ApiError> {
    check_fields(body, &["title", "brief", "goal_id", "project_id", "evidence", "context", "executor_type", "executor_id", "status"])?;
    check_text(body, "title", true)?;
    check_text(body, "brief", false)?;
    if let Some(g) = body["goal_id"].as_str() {
        goal(db, g)?;
    }
    let exec = executor(db, &body["executor_type"], &body["executor_id"])?;
    let status = body["status"].as_str().unwrap_or("backlog");
    if !["backlog", "ready", "cancelled"].contains(&status) {
        return Err(ApiError::invalid("A new task starts in backlog, ready or cancelled"));
    }
    if status == "ready" && exec.is_none() {
        return Err(ApiError::invalid("Choose who does the task before making it ready"));
    }
    let id = util::new_id();
    let t = now();
    let moved = status != "backlog";
    let doc = json!({
        "id": id, "title": body["title"], "brief": body["brief"], "goal_id": body["goal_id"], "project_id": "default", "evidence": body["evidence"],
        "context": if body["context"].is_array() { body["context"].clone() } else { json!([]) }, "origin": origin, "routine_id": null, "dedupe_key": null,
        "status": status, "user_id": null, "created_at": t, "updated_at": t, "deleted_at": null, "waiting_since": t,
        "transitions": if moved { json!([{"from": "backlog", "target": status, "reason": format!("Created in {status}"), "user_id": null, "created_at": t}]) } else { json!([]) },
        "executor_type": body["executor_type"], "executor_id": body["executor_id"], "accepted_by": null, "accepted_at": (status == "ready").then_some(t),
        "session_id": util::new_id(), "job_id": null, "sandboxed": false, "metadata": null, "result": null, "last_run": null,
    });
    db.put("task", &id, &doc)?;
    Ok(present(db, doc))
}

fn attempts(task: &Value) -> usize {
    task["transitions"].as_array().into_iter().flatten().filter(|t| t.get("attempt").is_some()).count()
}

/// Why a task cannot move to `target`, or `None` when it can.
fn blocker(task: &Value, target: &str) -> Option<String> {
    let from = util::str_of(task, "status");
    if target == "in_progress" {
        return if !["ready", "in_review"].contains(&from) || task["executor_id"].is_null() {
            Some("Only accepted work can be started".into())
        } else {
            None
        };
    }
    if !STATUSES.contains(&target) || from == target {
        return Some(format!("Invalid task transition from {from} to {target}"));
    }
    if from == "in_progress" {
        return Some("Cancel the run to leave In progress".into());
    }
    if target == "ready" && task["executor_id"].is_null() {
        return Some("Choose who does the task before making it ready".into());
    }
    if attempts(task) == 0 && target == "in_review" {
        return Some("Review requires a previous Task attempt".into());
    }
    if attempts(task) == 0 && target == "done" {
        return Some("Completion requires a previous Task attempt".into());
    }
    None
}

/// The approvals that a running task waits on, its own and its members'. All its runs share one session.
fn approvals(db: &Db, task: &Value) -> Vec<Value> {
    if task["status"] != "in_progress" {
        return vec![];
    }
    let q = Query { filters: vec![("session_id", task["session_id"].clone()), ("status", json!("pending"))], ..Default::default() };
    db.list("approval", q).map(|found| found.0).unwrap_or_default()
}

fn present(db: &Db, mut task: Value) -> Value {
    let from = util::str_of(&task, "status").to_owned();
    task["allowed_transitions"] = STATUSES
        .iter()
        .filter(|s| **s != from)
        .map(|s| {
            let why = blocker(&task, s);
            json!({"target": s, "allowed": why.is_none(), "reason": why, "starts_run": *s == "in_progress"})
        })
        .collect();
    let waits = approvals(db, &task);
    task["needs_input"] = waits.first().map(|a| json!({"run_id": a["run_id"], "reason": "Waiting for approval"})).into();
    task["pending_approvals"] = waits
        .iter()
        .map(|a| json!({"id": a["id"], "tool_names": a["context"]["tool_names"], "pause_type": a["pause_type"], "created_at": a["created_at"]}))
        .collect();
    task
}

pub fn task(db: &Db, id: &str) -> Result<Value, ApiError> {
    Ok(present(db, raw_task(db, id)?))
}

fn raw_task(db: &Db, id: &str) -> Result<Value, ApiError> {
    db.get("task", id)?.filter(|t| t["deleted_at"].is_null()).ok_or_else(|| ApiError::not_found("Task"))
}

pub fn tasks(db: &Db, goal: Option<&str>, status: Option<&str>, page: i64, limit: i64) -> Result<Value, ApiError> {
    let mut filters = vec![("deleted_at", Value::Null)];
    filters.extend(goal.map(|g| ("goal_id", json!(g))));
    filters.extend(status.map(|s| ("status", json!(s))));
    let (rows, total) = db.list("task", Query { filters, limit, offset: (page - 1) * limit, sort: Some("updated_at"), ..Default::default() })?;
    Ok(util::page(rows.into_iter().map(|t| present(db, t)).collect(), total, page, limit))
}

pub fn update_task(db: &Db, id: &str, body: &Value) -> Result<Value, ApiError> {
    check_fields(body, &["title", "brief", "goal_id", "evidence", "executor_type", "executor_id"])?;
    check_text(body, "title", body.get("title").is_some())?;
    check_text(body, "brief", false)?;
    if let Some(g) = body["goal_id"].as_str() {
        goal(db, g)?;
    }
    if body.get("executor_type").is_some() || body.get("executor_id").is_some() {
        executor(db, &body["executor_type"], &body["executor_id"])?;
    }
    raw_task(db, id)?;
    let doc = db.update::<ApiError>("task", id, |t| {
        if body.get("executor_id").is_some_and(|e| *e != t["executor_id"]) {
            if t["status"] == "in_progress" {
                return Err(ApiError::conflict("The task is running. Cancel the run before changing who does it."));
            }
            if body["executor_id"].is_null() && t["status"] == "ready" {
                return Err(ApiError::conflict("A ready task needs someone to do it"));
            }
            // A new executor starts from the brief, without the earlier one's conversation.
            t["session_id"] = json!(util::new_id());
        }
        for (k, v) in body.as_object().into_iter().flatten() {
            t[k] = v.clone();
        }
        t["updated_at"] = json!(now());
        Ok(())
    })?;
    doc.map(|t| present(db, t)).ok_or_else(|| ApiError::not_found("Task"))
}

pub fn delete_task(db: &Db, id: &str) -> Result<(), ApiError> {
    raw_task(db, id)?;
    db.update::<ApiError>("task", id, |t| {
        if t["status"] == "in_progress" {
            return Err(ApiError::conflict("The task is running. Cancel the run first."));
        }
        t["deleted_at"] = json!(now());
        Ok(())
    })?;
    Ok(())
}

fn record(task: &mut Value, target: &str, reason: &str, attempt: Option<usize>) {
    let mut entry = json!({"from": task["status"], "target": target, "reason": reason, "user_id": null, "created_at": now()});
    if let Some(n) = attempt {
        entry["attempt"] = json!(n);
    }
    if let Some(list) = task["transitions"].as_array_mut() {
        list.push(entry);
    }
    task["status"] = json!(target);
    task["updated_at"] = json!(now());
    task["waiting_since"] = json!(now());
}

pub fn transition(engine: &Arc<Engine>, id: &str, body: &Value) -> Result<Value, ApiError> {
    check_text(body, "target", true)?;
    check_text(body, "reason", true)?;
    let (target, reason) = (util::str_of(body, "target"), util::str_of(body, "reason"));
    if !body["executor_id"].is_null() {
        update_task(&engine.db, id, &json!({"executor_type": body["executor_type"], "executor_id": body["executor_id"]}))?;
    }
    if target == "in_progress" {
        start(engine, id, Some(reason))?;
        return task(&engine.db, id);
    }
    raw_task(&engine.db, id)?;
    let doc = engine.db.update::<ApiError>("task", id, |t| {
        if let Some(why) = blocker(t, target) {
            return Err(ApiError::conflict(why));
        }
        record(t, target, reason, None);
        if target == "ready" {
            t["accepted_at"] = json!(now());
        }
        Ok(())
    })?;
    doc.map(|t| present(&engine.db, t)).ok_or_else(|| ApiError::not_found("Task"))
}

/// Starts a run for an accepted task. `feedback` is what the person said when sending it back.
pub fn start(engine: &Arc<Engine>, id: &str, feedback: Option<&str>) -> Result<Started, ApiError> {
    let before = raw_task(&engine.db, id)?;
    executor(&engine.db, &before["executor_type"], &before["executor_id"])?;
    let revision = attempts(&before) > 0 && before["status"] == "in_review";
    let doc = engine
        .db
        .update::<ApiError>("task", id, |t| {
            if let Some(why) = blocker(t, "in_progress") {
                return Err(ApiError::conflict(why));
            }
            let n = attempts(t) + 1;
            record(t, "in_progress", feedback.unwrap_or("Started"), Some(n));
            Ok(())
        })?
        .ok_or_else(|| ApiError::not_found("Task"))?;
    let mut prompt = format!("Task: {}", util::str_of(&doc, "title"));
    if let Some(brief) = util::opt_str(&doc, "brief") {
        prompt += &format!("\n\n{brief}");
    }
    if let Some(g) = doc["goal_id"].as_str().and_then(|g| goal(&engine.db, g).ok()) {
        prompt += &format!("\n\nThis task serves the goal \"{}\". {}", util::str_of(&g, "name"), util::str_of(&g, "objective"));
    }
    if let Some(f) = feedback.filter(|_| revision) {
        prompt += &format!("\n\nYour last result was sent back with this note: {f}\n\nYour last result was:\n{}", util::str_of(&doc["result"], "content"));
    }
    let kind = Kind::parse(util::str_of(&doc, "executor_type")).expect("checked above");
    let options = RunOptions { session_id: util::opt_str(&doc, "session_id"), user_id: None, task_id: Some(id.into()) };
    match engine.start(kind, util::str_of(&doc, "executor_id"), prompt, options) {
        Ok(s) => {
            engine.db.update::<ApiError>("task", id, |t| {
                // A very short run may already have finished and recorded its result.
                if t["last_run"]["run_id"] != json!(s.run_id) {
                    t["job_id"] = json!(s.run_id);
                    t["last_run"] = json!({"run_id": s.run_id, "status": "RUNNING"});
                }
                Ok(())
            })?;
            Ok(s)
        }
        Err(e) => {
            engine.db.update::<ApiError>("task", id, |t| {
                record(t, "ready", &format!("Could not start: {}", e.text()), None);
                Ok(())
            })?;
            Err(e)
        }
    }
}

/// Called when a run that belongs to a task pauses, continues or ends.
pub fn run_changed(db: &Db, task: Option<&str>, run: &Value) {
    let Some(id) = task else { return };
    let changed = db.update::<ApiError>("task", id, |t| {
        if t["status"] != "in_progress" {
            return Ok(());
        }
        let status = util::str_of(run, "status");
        t["job_id"] = run["run_id"].clone();
        t["last_run"] = json!({"run_id": run["run_id"], "status": status, "session_id": run["session_id"]});
        match status {
            "COMPLETED" => {
                t["result"] = json!({"content": run["content"], "run_id": run["run_id"]});
                record(t, "in_review", "The run finished", None);
            }
            "ERROR" | "CANCELLED" => {
                let why = util::clip(util::str_of(run, "content"), 300);
                record(t, "ready", &format!("The run {}: {why}", if status == "ERROR" { "failed" } else { "was cancelled" }), None);
            }
            _ => {}
        }
        Ok(())
    });
    if let Err(e) = changed {
        tracing::error!("could not update task {id}: {}", e.text());
    }
}

/// Returns tasks to Ready whose run was lost when Chronos stopped.
pub fn recover(db: &Db) -> Result<(), ApiError> {
    for t in db.list("task", Query { filters: vec![("status", json!("in_progress"))], ..Default::default() })?.0 {
        let run = t["job_id"].as_str().and_then(|r| db.run(r).ok().flatten());
        let run = run.unwrap_or_else(|| json!({"run_id": null, "status": "ERROR", "content": "The run was lost"}));
        run_changed(db, t["id"].as_str(), &run);
    }
    Ok(())
}

pub fn attention(db: &Db) -> Result<Value, ApiError> {
    let running = Query { filters: vec![("status", json!("in_progress")), ("deleted_at", Value::Null)], ..Default::default() };
    let n = |sql: &str| db.count(&format!("SELECT count(*) FROM docs WHERE kind='task' AND json_extract(data,'$.deleted_at') IS NULL AND {sql}"), &[]);
    Ok(json!({
        "proposals": n("json_extract(data,'$.status')='backlog' AND json_extract(data,'$.origin')='agent'")?,
        "in_review": n("json_extract(data,'$.status')='in_review'")?,
        "needs_input": db.list("task", running)?.0.iter().filter(|t| !approvals(db, t).is_empty()).count(),
        "failed": n("json_extract(data,'$.status')='ready' AND json_extract(data,'$.last_run.status')='ERROR'")?,
    }))
}
