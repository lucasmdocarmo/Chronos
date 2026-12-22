//! Everything around runs: sessions, memories, knowledge, traces, metrics, evaluations, schedules, goals.
use super::*;
use crate::{db::Query, engine, error::ApiResult, evals, goals, knowledge, scheduler, tools, trace};
use axum::{
    Json,
    extract::Path,
    routing::{get, post},
};
use std::collections::BTreeMap;

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/sessions", get(sessions))
        .route("/sessions/{id}", get(session).patch(update_session).delete(delete_session))
        .route("/sessions/{id}/rename", post(update_session))
        .route("/sessions/{id}/runs", get(session_runs))
        .route("/memories", get(memories).post(create_memory))
        .route("/memories/{id}", get(memory).patch(update_memory).delete(delete_memory))
        .route("/memory_topics", get(topics))
        .route("/user_memory_stats", get(memory_stats))
        .route("/knowledge/content", get(contents).post(add_content))
        .route("/knowledge/content/{id}", get(content).delete(delete_content))
        .route("/knowledge/search", post(search))
        .route("/traces", get(traces))
        .route("/traces/{id}", get(trace_detail))
        .route("/metrics", get(metrics))
        .route("/metrics/refresh", post(refresh))
        .route("/os/metrics/tokens", get(token_metrics))
        .route("/os/metrics/runs", get(run_metrics))
        .route("/os/metrics/latency", get(latency_metrics))
        .route("/os/metrics/models", get(model_metrics))
        .route("/eval-runs", get(eval_runs).post(create_eval).delete(delete_evals))
        .route("/eval-runs/{id}", get(eval_run))
        .route("/schedules", get(schedules).post(create_schedule))
        .route("/schedules/{id}", get(schedule).patch(update_schedule).delete(delete_schedule))
        .route("/schedules/{id}/enable", post(|s, p| toggle(s, p, true)))
        .route("/schedules/{id}/disable", post(|s, p| toggle(s, p, false)))
        .route("/schedules/{id}/trigger", post(trigger))
        .route("/schedules/{id}/runs", get(schedule_runs))
        .route("/company/details", get(company).patch(update_company))
        .route("/company/attention", get(attention))
        .route("/company/goals", get(goal_list).post(create_goal))
        .route("/company/goals/{id}", get(goal).patch(update_goal).delete(delete_goal))
        .route("/company/tasks", get(task_list).post(create_task))
        .route("/company/tasks/{id}", get(task).patch(update_task).delete(delete_task))
        .route("/company/tasks/{id}/transitions", post(move_task))
        .route("/company/tasks/{id}/runs", get(task_runs).post(start_task))
}

fn created(v: Value) -> Response {
    (StatusCode::CREATED, Json(v)).into_response()
}

// ---- sessions ---------------------------------------------------------------------------------

fn session_metrics(app: &App, id: &str) -> Result<Value, ApiError> {
    let rows = app.engine.db.rows(
        "SELECT model AS id, provider, sum(input_tokens) AS input_tokens, sum(output_tokens) AS output_tokens, sum(input_tokens+output_tokens) AS total_tokens
         FROM runs WHERE session_id=?1 AND model IS NOT NULL GROUP BY model, provider",
        &[json!(id)],
    )?;
    let sum = |k: &str| rows.iter().filter_map(|r| r[k].as_i64()).sum::<i64>();
    Ok(json!({"input_tokens": sum("input_tokens"), "output_tokens": sum("output_tokens"), "total_tokens": sum("total_tokens"), "details": {"model": rows}}))
}

fn session_summary(app: &App, s: &Value) -> Result<Value, ApiError> {
    let kind = util::str_of(s, "type");
    let m = session_metrics(app, util::str_of(s, "id"))?;
    Ok(util::drop_nulls(json!({
        "session_id": s["id"], "session_name": s["name"], "session_state": crate::db::parse(util::str_of(s, "state")), "session_type": kind,
        "created_at": util::iso(s["created_at"].as_i64().unwrap_or(0)), "updated_at": util::iso(s["updated_at"].as_i64().unwrap_or(0)),
        "user_id": s["user_id"], format!("{kind}_id"): s["component_id"], "total_tokens": m["total_tokens"], "metrics": m,
    })))
}

async fn sessions(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut clause = String::from("1=1");
    let mut args = Vec::new();
    for (param, column) in [("type", "type"), ("component_id", "component_id"), ("user_id", "user_id")] {
        if let Some(v) = wanted(&q, param) {
            clause += &format!(" AND {column}=?");
            args.push(json!(v));
        }
    }
    if let Some(n) = wanted(&q, "session_name") {
        clause += " AND instr(lower(name), lower(?))>0";
        args.push(json!(n));
    }
    let total = app.engine.db.count(&format!("SELECT count(*) FROM sessions WHERE {clause}"), &args)?;
    args.extend([json!(limit), json!((page - 1) * limit)]);
    let rows = app.engine.db.rows(&format!("SELECT * FROM sessions WHERE {clause} ORDER BY updated_at DESC, rowid DESC LIMIT ? OFFSET ?"), &args)?;
    let rows = rows.iter().map(|s| session_summary(&app, s)).collect::<Result<_, _>>()?;
    Ok(Json(util::page(rows, total, page, limit)))
}

fn find_session(app: &App, id: &str, q: &HashMap<String, String>) -> Result<Value, ApiError> {
    let kind = wanted(q, "type");
    let label = match kind.unwrap_or("agent") {
        "team" => "Team",
        "workflow" => "Workflow",
        _ => "Agent",
    };
    app.engine
        .db
        .session(id)?
        .filter(|s| kind.is_none_or(|k| s["type"] == k))
        .ok_or_else(|| ApiError::new(404, format!("{label} Session with id '{id}' not found")))
}

fn session_detail(app: &App, s: &Value) -> Result<Value, ApiError> {
    let mut v = session_summary(app, s)?;
    let kind = util::str_of(s, "type").to_owned();
    v[format!("{kind}_session_id")] = s["id"].clone();
    let comp = crate::config::Kind::parse(&kind).and_then(|k| crate::config::Component::load(&app.engine.db, k, util::str_of(s, "component_id")).ok().flatten());
    if let Some(c) = comp.filter(|c| c.kind != crate::config::Kind::Workflow) {
        let m = c.model();
        v[format!("{kind}_data")] = json!({"name": c.name, format!("{kind}_id"): c.id, "model": {"id": m.id, "provider": m.provider, "name": m.provider}});
    }
    let mut chat = Vec::new();
    for r in app.engine.db.session_runs(util::str_of(s, "id"))? {
        chat.extend(r["messages"].as_array().into_iter().flatten().filter(|m| m["role"] != "system" && m["from_history"] != true).cloned());
    }
    v["chat_history"] = json!(chat);
    Ok(v)
}

async fn session(State(app): AppState, Path(id): Path<String>, q: Params) -> ApiResult {
    Ok(Json(session_detail(&app, &find_session(&app, &id, &q)?)?))
}

async fn update_session(State(app): AppState, Path(id): Path<String>, q: Params, Body(body): Body) -> ApiResult {
    find_session(&app, &id, &q)?;
    if let Some(name) = body.get("session_name") {
        let name = name.as_str().filter(|n| !n.trim().is_empty()).ok_or_else(|| ApiError::invalid("session_name must be non-empty text"))?;
        app.engine.db.exec("UPDATE sessions SET name=?2, updated_at=?3 WHERE id=?1", &[json!(id), json!(name), json!(util::now())])?;
    }
    Ok(Json(session_detail(&app, &find_session(&app, &id, &q)?)?))
}

async fn delete_session(State(app): AppState, Path(id): Path<String>, q: Params) -> ApiResult<Response> {
    find_session(&app, &id, &q)?;
    let active = app.engine.db.count("SELECT count(*) FROM runs WHERE session_id=?1 AND status IN ('RUNNING','PENDING','PAUSED')", &[json!(id)])?;
    if active > 0 {
        return Err(ApiError::conflict("This session has a run that is active or waiting for approval. Cancel it first."));
    }
    app.engine.db.delete_session(&id)?;
    Ok(no_content())
}

async fn session_runs(State(app): AppState, Path(id): Path<String>, q: Params) -> ApiResult {
    find_session(&app, &id, &q)?;
    let runs = app.engine.db.session_runs(&id)?;
    Ok(Json(
        runs.iter()
            .enumerate()
            .map(|(i, r)| {
                let mut v = engine::public(&app.engine.db, r);
                v["run_index"] = json!(i);
                v["parent_run_id"] = json!("");
                v["run_input"] = r["input"]["input_content"].as_str().or(r["input"].as_str()).into();
                v["run_response_format"] = json!("text");
                v["created_at"] = json!(util::iso(r["created_at"].as_i64().unwrap_or(0)));
                for k in ["reasoning_steps", "references", "reasoning_messages", "images", "videos", "audio", "files"] {
                    v[k] = json!([]);
                }
                if v.get("reasoning_content").is_none() {
                    v["reasoning_content"] = json!("");
                }
                v["input_media"] = json!({"images": [], "videos": [], "audios": [], "files": []});
                v
            })
            .collect(),
    ))
}

// ---- memories ---------------------------------------------------------------------------------

async fn memories(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let filters = wanted(&q, "user_id").map(|u| ("user_id", json!(u))).into_iter().collect();
    let contains = wanted(&q, "search_content").map(|s| ("memory", s.to_owned()));
    let (rows, total) = app.engine.db.list("memory", Query { filters, contains, limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows, total, page, limit)))
}

fn memory_text(body: &Value) -> Result<&str, ApiError> {
    match body.get("memory") {
        None => Err(ApiError::missing("memory", body.clone())),
        Some(m) => m.as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| ApiError::invalid("memory must be non-empty text")),
    }
}

async fn create_memory(State(app): AppState, Body(body): Body) -> ApiResult {
    let user = util::opt_str(&body, "user_id").unwrap_or_else(|| "default".into());
    Ok(Json(tools::add_memory(&app.engine.db, &user, memory_text(&body)?, body["topics"].clone())?))
}

fn find_memory(app: &App, id: &str) -> Result<Value, ApiError> {
    app.engine.db.get("memory", id)?.ok_or_else(|| ApiError::new(404, format!("Memory with ID {id} not found")))
}

async fn memory(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(find_memory(&app, &id)?))
}

async fn update_memory(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    find_memory(&app, &id)?;
    let text = memory_text(&body)?;
    let doc = app.engine.db.update::<ApiError>("memory", &id, |m| {
        m["memory"] = json!(text);
        if body["topics"].is_array() {
            m["topics"] = body["topics"].clone();
        }
        m["updated_at"] = json!(util::iso(util::now()));
        Ok(())
    })?;
    Ok(Json(doc.unwrap_or_default()))
}

async fn delete_memory(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    find_memory(&app, &id)?;
    app.engine.db.delete("memory", &id)?;
    Ok(no_content())
}

async fn topics(State(app): AppState) -> ApiResult {
    let mut all: Vec<String> = Vec::new();
    for m in app.engine.db.all("memory")? {
        all.extend(m["topics"].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned));
    }
    all.sort();
    all.dedup();
    Ok(Json(json!(all)))
}

async fn memory_stats(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut users: BTreeMap<String, (i64, String)> = BTreeMap::new();
    for m in app.engine.db.all("memory")? {
        let e = users.entry(util::str_of(&m, "user_id").into()).or_default();
        e.0 += 1;
        e.1 = e.1.clone().max(util::str_of(&m, "updated_at").into());
    }
    let total = users.len() as i64;
    let rows = users
        .into_iter()
        .skip(((page - 1) * limit) as usize)
        .take(limit as usize)
        .map(|(u, (n, t))| json!({"user_id": u, "total_memories": n, "last_memory_updated_at": t}))
        .collect();
    Ok(Json(util::page(rows, total, page, limit)))
}

// ---- knowledge --------------------------------------------------------------------------------

async fn contents(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let (rows, total) = app.engine.db.list("content", Query { limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows, total, page, limit)))
}

async fn content(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(app.engine.db.get("content", &id)?.ok_or_else(|| ApiError::not_found("Content"))?))
}

async fn delete_content(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    if !knowledge::delete(&app.engine.db, &id)? {
        return Err(ApiError::not_found("Content"));
    }
    Ok(no_content())
}

async fn add_content(State(app): AppState, form: Form) -> ApiResult<Response> {
    let name = form.text("name");
    let description = form.text("description");
    let metadata = form.text("metadata").and_then(|m| serde_json::from_str(&m).ok()).unwrap_or(json!({}));
    let (name, kind, origin, text) = if let Some(f) = &form.file {
        let text = String::from_utf8(f.bytes.clone())
            .ok()
            .filter(|t| !t.contains('\0'))
            .ok_or_else(|| ApiError::new(415, "Chronos reads text files only: txt, md, csv, json, html and code. Convert PDF and Word files to text first."))?;
        let html = f.kind.contains("html") || f.name.to_lowercase().ends_with(".html");
        (name.unwrap_or_else(|| f.name.clone()), f.kind.clone(), None, if html { tools::html_text(&text) } else { text })
    } else if let Some(url) = form.text("url") {
        let text = tools::read_url(&url).await.map_err(ApiError::bad)?;
        (name.unwrap_or_else(|| url.clone()), "text/html".into(), Some(url), text)
    } else if let Some(text) = form.text("text_content") {
        (name.unwrap_or_else(|| util::clip(&text, 40)), "text/plain".into(), None, text)
    } else {
        return Err(ApiError::invalid("Send a file, a url or text_content"));
    };
    if text.trim().is_empty() {
        return Err(ApiError::invalid("No text was found to add"));
    }
    let doc = knowledge::add(&app.engine.db, &name, description.as_deref(), &kind, origin.as_deref(), metadata, &text)?;
    Ok((StatusCode::ACCEPTED, Json(doc)).into_response())
}

async fn search(State(app): AppState, Body(body): Body) -> ApiResult {
    let query = util::str_of(&body, "query");
    if query.trim().is_empty() {
        return Err(ApiError::missing("query", body.clone()));
    }
    let max = body["max_results"].as_i64().unwrap_or(10).clamp(1, 100);
    let rows: Vec<Value> = knowledge::search(&app.engine.db, query, max)?
        .iter()
        .map(|h| json!({"id": h["id"].to_string(), "content": h["content"], "name": h["name"], "meta_data": {"position": h["position"], "score": h["score"]},
                        "usage": null, "reranking_score": null, "content_id": h["content_id"], "content_origin": null, "size": util::str_of(h, "content").len()}))
        .collect();
    let n = rows.len() as i64;
    Ok(Json(util::page(rows, n, 1, max)))
}

// ---- traces and metrics ------------------------------------------------------------------------

async fn traces(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut filters = Vec::new();
    for key in ["run_id", "session_id", "user_id", "status"] {
        filters.extend(wanted(&q, key).map(|v| (key, v.to_owned())));
    }
    for kind in ["agent", "team", "workflow"] {
        if let Some(id) = wanted(&q, &format!("{kind}_id")) {
            filters.push(("component_kind", kind.into()));
            filters.push(("component_id", id.to_owned()));
        }
    }
    Ok(Json(trace::list(&app.engine.db, &filters, limit, page)?))
}

async fn trace_detail(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(trace::detail(&app.engine.db, &id)?.ok_or_else(|| ApiError::not_found("Trace"))?))
}

const DAY: i64 = 86_400;

fn day(text: &str, field: &str) -> Result<i64, ApiError> {
    let d = chrono::NaiveDate::parse_from_str(text, "%Y-%m-%d").map_err(|_| ApiError::invalid(format!("{field} must be a date such as 2026-01-31")))?;
    Ok(d.and_hms_opt(0, 0, 0).expect("midnight").and_utc().timestamp())
}

/// The first and last day asked for, as midnights in UTC. Defaults to the last 30 days.
fn window(q: &HashMap<String, String>) -> Result<(i64, i64), ApiError> {
    let today = util::now() / DAY * DAY;
    let end = wanted(q, "ending_date").map(|d| day(d, "ending_date")).transpose()?.unwrap_or(today);
    let start = wanted(q, "starting_date").map(|d| day(d, "starting_date")).transpose()?.unwrap_or(end - 29 * DAY);
    if start > end || end - start > 366 * DAY {
        return Err(ApiError::invalid("Choose a period of at most one year that ends after it starts"));
    }
    Ok((start, end))
}

fn daily(app: &App, start: i64, end: i64) -> Result<Vec<Value>, ApiError> {
    let db = &app.engine.db;
    let range = [json!(start), json!(end + DAY)];
    let rows = db.rows(
        "SELECT created_at/86400*86400 AS day, kind, count(*) AS runs, count(DISTINCT session_id) AS sessions,
                sum(input_tokens) AS input, sum(output_tokens) AS output, max(updated_at) AS updated
         FROM runs WHERE created_at>=?1 AND created_at<?2 GROUP BY 1, 2 ORDER BY 1",
        &range,
    )?;
    let models = db.rows(
        "SELECT created_at/86400*86400 AS day, model AS model_id, provider AS model_provider, count(*) AS count
         FROM runs WHERE model IS NOT NULL AND created_at>=?1 AND created_at<?2 GROUP BY 1, 2, 3",
        &range,
    )?;
    let users = db.rows("SELECT created_at/86400*86400 AS day, count(DISTINCT user_id) AS n FROM runs WHERE created_at>=?1 AND created_at<?2 GROUP BY 1", &range)?;
    let mut days: BTreeMap<i64, Value> = BTreeMap::new();
    for r in &rows {
        let at = r["day"].as_i64().unwrap_or(0);
        let d = days.entry(at).or_insert_with(|| {
            let date = util::iso(at);
            let mut v = json!({"id": format!("{}_daily", &date[..10]), "date": date, "created_at": util::iso(at), "updated_at": null, "model_metrics": [],
                "token_metrics": {"input_tokens": 0, "output_tokens": 0, "total_tokens": 0, "audio_input_tokens": 0, "audio_output_tokens": 0, "audio_total_tokens": 0,
                                  "cache_read_tokens": 0, "cache_write_tokens": 0, "reasoning_tokens": 0, "cost": null}});
            for k in ["agent", "team", "workflow"] {
                v[format!("{k}_runs_count")] = json!(0);
                v[format!("{k}_sessions_count")] = json!(0);
            }
            v
        });
        let kind = util::str_of(r, "kind");
        d[format!("{kind}_runs_count")] = r["runs"].clone();
        d[format!("{kind}_sessions_count")] = r["sessions"].clone();
        d["updated_at"] = json!(util::iso(r["updated"].as_i64().unwrap_or(0)));
        let t = &mut d["token_metrics"];
        let (i, o) = (r["input"].as_i64().unwrap_or(0), r["output"].as_i64().unwrap_or(0));
        for (k, n) in [("input_tokens", i), ("output_tokens", o), ("total_tokens", i + o)] {
            t[k] = json!(t[k].as_i64().unwrap_or(0) + n);
        }
    }
    for (at, d) in &mut days {
        d["users_count"] = users.iter().find(|u| u["day"] == *at).map_or(json!(0), |u| u["n"].clone());
        d["model_metrics"] = models
            .iter()
            .filter(|m| m["day"] == *at)
            .map(|m| json!({"model_id": m["model_id"], "model_provider": m["model_provider"], "count": m["count"], "cost": null}))
            .collect();
    }
    Ok(days.into_values().collect())
}

async fn metrics(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    let now = util::iso(util::now());
    Ok(Json(json!({"metrics": daily(&app, start, end)?, "updated_at": now,
                   "refresh": {"status": "completed", "started_at": now, "finished_at": now, "error": null}})))
}

/// Metrics are computed when read, so this only returns them.
async fn refresh(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    Ok(Json(json!(daily(&app, start, end)?)))
}

fn series(start: i64, end: i64, empty: Value, rows: &[Value]) -> Vec<Value> {
    (start..=end)
        .step_by(DAY as usize)
        .map(|at| {
            let mut v = rows.iter().find(|r| r["day"] == at).cloned().unwrap_or_else(|| empty.clone());
            if let Some(m) = v.as_object_mut() {
                m.remove("day");
                m.insert("date".into(), json!(util::iso(at)));
            }
            v
        })
        .collect()
}

fn wrap(mut v: Value, start: i64, end: i64) -> Json<Value> {
    v["window_days"] = json!((end - start) / DAY + 1);
    v["updated_at"] = json!(util::iso(util::now()));
    v["db_ids"] = json!({"chronos": util::iso(util::now())});
    v["skipped_db_ids"] = json!({});
    Json(v)
}

fn change(now: i64, before: i64) -> Value {
    if before == 0 { Value::Null } else { json!(((now - before) as f64 / before as f64 * 1000.0).round() / 10.0) }
}

async fn token_metrics(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    let db = &app.engine.db;
    let rows = db.rows(
        "SELECT created_at/86400*86400 AS day, sum(input_tokens+output_tokens) AS tokens_count FROM runs WHERE created_at>=?1 AND created_at<?2 GROUP BY 1",
        &[json!(start), json!(end + DAY)],
    )?;
    let sum = |a: i64, b: i64| db.count("SELECT coalesce(sum(input_tokens+output_tokens),0) FROM runs WHERE created_at>=?1 AND created_at<?2", &[json!(a), json!(b)]);
    let span = end + DAY - start;
    let (now, before) = (sum(start, end + DAY)?, sum(start - span, start)?);
    let v = json!({"metrics": series(start, end, json!({"tokens_count": 0}), &rows), "total_tokens": now, "previous_total_tokens": before, "change_percent": change(now, before)});
    Ok(wrap(v, start, end))
}

async fn run_metrics(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    let db = &app.engine.db;
    let rows = db.rows(
        "SELECT created_at/86400*86400 AS day, sum(kind='agent') AS agent_runs_count, sum(kind='team') AS team_runs_count, sum(kind='workflow') AS workflow_runs_count,
                count(*) AS runs_count, sum(status='ERROR') AS failed_runs_count FROM runs WHERE created_at>=?1 AND created_at<?2 GROUP BY 1",
        &[json!(start), json!(end + DAY)],
    )?;
    let count = |a: i64, b: i64| db.count("SELECT count(*) FROM runs WHERE created_at>=?1 AND created_at<?2", &[json!(a), json!(b)]);
    let span = end + DAY - start;
    let (now, before) = (count(start, end + DAY)?, count(start - span, start)?);
    let empty = json!({"agent_runs_count": 0, "team_runs_count": 0, "workflow_runs_count": 0, "runs_count": 0, "failed_runs_count": 0});
    Ok(wrap(json!({"metrics": series(start, end, empty, &rows), "total_runs": now, "previous_total_runs": before, "change_percent": change(now, before)}), start, end))
}

fn summarize(prefix: &str, values: &mut [f64], out: &mut Value) {
    values.sort_by(f64::total_cmp);
    let n = values.len();
    let ms = |x: f64| json!((x * 1000.0).round());
    let (avg, median, p95, max) = if n == 0 {
        (Value::Null, Value::Null, Value::Null, Value::Null)
    } else {
        let median = if n % 2 == 1 { values[n / 2] } else { (values[n / 2 - 1] + values[n / 2]) / 2.0 };
        let p95 = values[((n as f64 * 0.95).ceil() as usize).clamp(1, n) - 1];
        (ms(values.iter().sum::<f64>() / n as f64), ms(median), ms(p95), ms(values[n - 1]))
    };
    for (k, v) in [("avg", avg), ("median", median), ("p95", p95), ("max", max)] {
        out[format!("{k}_{prefix}_ms")] = v;
    }
}

async fn latency_metrics(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    let range = [json!(start), json!(end + DAY)];
    let runs = app.engine.db.rows("SELECT created_at/86400*86400 AS day, duration, ttft FROM runs WHERE created_at>=?1 AND created_at<?2 AND duration IS NOT NULL", &range)?;
    let calls = app.engine.db.rows("SELECT CAST(start AS INTEGER)/86400*86400 AS day, end-start AS took FROM spans WHERE type='LLM' AND start>=?1 AND start<?2 AND end IS NOT NULL", &range)?;
    let build = |at: Option<i64>| {
        let on = |r: &&Value| at.is_none_or(|d| r["day"] == d);
        let pick = |rows: &[Value], k: &str| rows.iter().filter(on).filter_map(|r| r[k].as_f64()).collect::<Vec<f64>>();
        let mut v = json!({"runs_count": runs.iter().filter(on).count()});
        summarize("duration", &mut pick(&runs, "duration"), &mut v);
        summarize("time_to_first_token", &mut pick(&runs, "ttft"), &mut v);
        summarize("model_call", &mut pick(&calls, "took"), &mut v);
        v
    };
    let days: Vec<Value> = (start..=end)
        .step_by(DAY as usize)
        .map(|at| {
            let mut v = build(Some(at));
            v["date"] = json!(util::iso(at));
            v
        })
        .collect();
    let mut v = build(None);
    v["metrics"] = json!(days);
    Ok(wrap(v, start, end))
}

async fn model_metrics(State(app): AppState, q: Params) -> ApiResult {
    let (start, end) = window(&q)?;
    let mut rows = app.engine.db.rows(
        "SELECT model AS model_id, provider AS model_provider, count(*) AS runs_count, sum(input_tokens+output_tokens) AS total_tokens
         FROM runs WHERE model IS NOT NULL AND created_at>=?1 AND created_at<?2 GROUP BY 1, 2 ORDER BY 3 DESC",
        &[json!(start), json!(end + DAY)],
    )?;
    let total: i64 = rows.iter().filter_map(|r| r["runs_count"].as_i64()).sum();
    for r in &mut rows {
        r["runs_share"] = json!((r["runs_count"].as_i64().unwrap_or(0) as f64 / total.max(1) as f64 * 1000.0).round() / 10.0);
    }
    Ok(wrap(json!({"models": rows, "total_model_runs": total}), start, end))
}

// ---- evaluations -------------------------------------------------------------------------------

async fn eval_runs(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut filters = Vec::new();
    for key in ["agent_id", "team_id", "eval_type"] {
        filters.extend(wanted(&q, key).map(|v| (key, json!(v))));
    }
    let (rows, total) = app.engine.db.list("eval", Query { filters, limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows, total, page, limit)))
}

async fn eval_run(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(app.engine.db.get("eval", &id)?.ok_or_else(|| ApiError::not_found("Eval run"))?))
}

async fn create_eval(State(app): AppState, Body(body): Body) -> ApiResult {
    Ok(Json(evals::run(&app.engine, &body).await?))
}

async fn delete_evals(State(app): AppState, Body(body): Body) -> ApiResult<Response> {
    for id in body["eval_run_ids"].as_array().ok_or_else(|| ApiError::missing("eval_run_ids", body.clone()))? {
        app.engine.db.delete("eval", id.as_str().unwrap_or(""))?;
    }
    Ok(no_content())
}

// ---- schedules ---------------------------------------------------------------------------------

fn find_schedule(app: &App, id: &str) -> Result<Value, ApiError> {
    app.engine.db.get("schedule", id)?.ok_or_else(|| ApiError::not_found("Schedule"))
}

async fn schedules(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 100)?;
    let (rows, total) = app.engine.db.list("schedule", Query { limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows, total, page, limit)))
}

async fn schedule(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(find_schedule(&app, &id)?))
}

async fn create_schedule(State(app): AppState, Body(body): Body) -> ApiResult<Response> {
    let doc = scheduler::build(&app.engine.db, &body, None)?;
    app.engine.db.put("schedule", util::str_of(&doc, "id"), &doc)?;
    Ok(created(doc))
}

async fn update_schedule(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    let doc = scheduler::build(&app.engine.db, &body, Some(&find_schedule(&app, &id)?))?;
    app.engine.db.put("schedule", &id, &doc)?;
    Ok(Json(doc))
}

async fn delete_schedule(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    find_schedule(&app, &id)?;
    app.engine.db.delete("schedule", &id)?;
    Ok(no_content())
}

async fn toggle(State(app): AppState, Path(id): Path<String>, on: bool) -> ApiResult {
    find_schedule(&app, &id)?;
    let doc = app.engine.db.update::<ApiError>("schedule", &id, |s| {
        s["enabled"] = json!(on);
        s["updated_at"] = json!(util::now());
        if on {
            s["next_run_at"] = json!(scheduler::next_run(util::str_of(s, "cron"), util::str_of(s, "timezone"))?);
        }
        Ok(())
    })?;
    let d = doc.unwrap_or_default();
    Ok(Json(json!({"id": d["id"], "name": d["name"], "enabled": d["enabled"], "next_run_at": d["next_run_at"], "updated_at": d["updated_at"]})))
}

async fn trigger(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    let s = find_schedule(&app, &id)?;
    tokio::spawn(scheduler::fire(app.engine.clone(), s));
    Ok(Json(json!({"schedule_id": id, "status": "triggered"})))
}

async fn schedule_runs(State(app): AppState, Path(id): Path<String>, q: Params) -> ApiResult {
    find_schedule(&app, &id)?;
    let (page, limit) = paging(&q, 100)?;
    let q = Query { filters: vec![("schedule_id", json!(id))], limit, offset: (page - 1) * limit, ..Default::default() };
    let (mut rows, total) = app.engine.db.list("schedule_run", q)?;
    for r in rows.iter_mut().filter(|r| r["status"] == "paused") {
        // The schedule recorded that its run waits for approval. The run has gone on since, if it was answered.
        let run = app.engine.db.run_row(util::str_of(r, "run_id"))?.unwrap_or_default();
        r["status"] = json!(match util::str_of(&run, "status") {
            "COMPLETED" => "success",
            "ERROR" | "CANCELLED" => "failed",
            "RUNNING" => "running",
            _ => "paused",
        });
    }
    Ok(Json(util::page(rows, total, page, limit)))
}

// ---- goals and tasks ---------------------------------------------------------------------------

fn company_doc(app: &App) -> Result<Value, ApiError> {
    Ok(app.engine.db.get("setting", "company")?.unwrap_or_else(|| json!({"id": "company", "name": "Company", "description": null, "created_at": app.started, "updated_at": app.started})))
}

async fn company(State(app): AppState) -> ApiResult {
    Ok(Json(company_doc(&app)?))
}

async fn update_company(State(app): AppState, Body(body): Body) -> ApiResult {
    let mut doc = company_doc(&app)?;
    for k in ["name", "description"] {
        if let Some(v) = body.get(k) {
            doc[k] = v.clone();
        }
    }
    if util::str_of(&doc, "name").trim().is_empty() {
        return Err(ApiError::invalid("name must be non-empty text"));
    }
    doc["updated_at"] = json!(util::now());
    app.engine.db.put("setting", "company", &doc)?;
    Ok(Json(doc))
}

async fn attention(State(app): AppState) -> ApiResult {
    Ok(Json(goals::attention(&app.engine.db)?))
}

async fn goal_list(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    Ok(Json(goals::goals(&app.engine.db, page, limit)?))
}

async fn create_goal(State(app): AppState, Body(body): Body) -> ApiResult<Response> {
    Ok(created(goals::create_goal(&app.engine.db, &body)?))
}

async fn goal(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(goals::goal(&app.engine.db, &id)?))
}

async fn update_goal(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    Ok(Json(goals::update_goal(&app.engine.db, &id, &body)?))
}

async fn delete_goal(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    goals::delete_goal(&app.engine.db, &id)?;
    Ok(no_content())
}

async fn task_list(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    Ok(Json(goals::tasks(&app.engine.db, wanted(&q, "goal_id"), wanted(&q, "status"), page, limit)?))
}

async fn create_task(State(app): AppState, Body(body): Body) -> ApiResult<Response> {
    Ok(created(goals::create_task(&app.engine.db, &body, "human")?))
}

async fn task(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(goals::task(&app.engine.db, &id)?))
}

async fn update_task(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    Ok(Json(goals::update_task(&app.engine.db, &id, &body)?))
}

async fn delete_task(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    goals::delete_task(&app.engine.db, &id)?;
    Ok(no_content())
}

async fn move_task(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    Ok(Json(goals::transition(&app.engine, &id, &body)?))
}

async fn start_task(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    let s = goals::start(&app.engine, &id, None)?;
    Ok((StatusCode::ACCEPTED, Json(json!({"task_id": id, "run_id": s.run_id, "session_id": s.session_id, "status": "PENDING"}))).into_response())
}

async fn task_runs(State(app): AppState, Path(id): Path<String>, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let task = goals::task(&app.engine.db, &id)?;
    let mut runs = app.engine.db.session_runs(util::str_of(&task, "session_id"))?;
    runs.reverse();
    let total = runs.len() as i64;
    let rows = runs.iter().skip(((page - 1) * limit) as usize).take(limit as usize).map(|r| engine::public(&app.engine.db, r)).collect();
    Ok(Json(util::page(rows, total, page, limit)))
}
