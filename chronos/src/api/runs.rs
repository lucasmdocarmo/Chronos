//! Starting, reading, continuing and cancelling runs, and the approvals they wait on.
use super::*;
use crate::{
    config::Kind,
    db::Query,
    engine::{self, RunOptions, Started},
    error::ApiResult,
};
use axum::{
    Json,
    extract::Path,
    response::sse::{Event, KeepAlive, Sse},
    routing::{get, post},
};
use std::convert::Infallible;

pub fn routes() -> Router<Arc<App>> {
    let mut r = Router::new()
        .route("/approvals", get(approvals))
        .route("/approvals/count", get(approval_count))
        .route("/approvals/{id}", get(approval).delete(delete_approval))
        .route("/approvals/{id}/status", get(approval_status))
        .route("/approvals/{id}/resolve", post(resolve));
    for (plural, kind) in [("agents", Kind::Agent), ("teams", Kind::Team), ("workflows", Kind::Workflow)] {
        r = r
            .route(&format!("/{plural}/{{id}}/runs"), get(move |s, p, q| list(s, p, q, kind)).post(move |s, p, f| create(s, p, f, kind)))
            .route(&format!("/{plural}/{{id}}/runs/{{run}}"), get(move |s, p| read(s, p, kind)))
            .route(&format!("/{plural}/{{id}}/runs/{{run}}/continue"), post(move |s, p, f| proceed(s, p, f, kind)))
            .route(&format!("/{plural}/{{id}}/runs/{{run}}/cancel"), post(move |s, p| cancel(s, p, kind)));
    }
    r
}

/// Sends a run's events as they happen, or waits for it and returns the finished run.
async fn respond(app: &App, mut started: Started, stream: bool) -> ApiResult<Response> {
    if stream {
        let events = async_stream::stream! {
            while let Some(e) = started.events.recv().await {
                let event = Event::default().event(util::str_of(&e, "event")).data(e.to_string());
                yield Ok::<_, Infallible>(event);
            }
        };
        return Ok(Sse::new(events).keep_alive(KeepAlive::default()).into_response());
    }
    let run = started.done.await.map_err(|_| ApiError::new(500, "The run ended unexpectedly"))?;
    Ok(Json(engine::public(&app.engine.db, &run)).into_response())
}

async fn create(State(app): AppState, Path(id): Path<String>, form: Form, kind: Kind) -> ApiResult<Response> {
    let message = form.text("message").filter(|m| !m.trim().is_empty());
    // An unknown agent is reported before a missing message.
    crate::config::Component::require(&app.engine.db, kind, &id)?;
    let message = message.ok_or_else(|| ApiError::missing("message", Value::Null))?;
    let options = RunOptions { session_id: form.text("session_id"), user_id: form.text("user_id"), task_id: None };
    let started = app.engine.start(kind, &id, message, options)?;
    if form.flag("background", false) {
        let run = json!({"run_id": started.run_id, "session_id": started.session_id, format!("{}_id", kind.as_str()): id, "status": "PENDING"});
        return Ok((StatusCode::ACCEPTED, Json(run)).into_response());
    }
    respond(&app, started, form.flag("stream", true)).await
}

/// The run's row, if it belongs to the component in the path.
fn owned(app: &App, kind: Kind, id: &str, run: &str) -> Result<Value, ApiError> {
    app.engine
        .db
        .run_row(run)?
        .filter(|r| r["kind"] == kind.as_str() && r["component_id"] == id)
        .ok_or_else(|| ApiError::not_found("Run"))
}

async fn read(State(app): AppState, Path((id, run)): Path<(String, String)>, kind: Kind) -> ApiResult {
    owned(&app, kind, &id, &run)?;
    let doc = app.engine.db.run(&run)?.ok_or_else(|| ApiError::not_found("Run"))?;
    let mut v = engine::public(&app.engine.db, &doc);
    v["events"] = json!([]);
    Ok(Json(v))
}

async fn list(State(app): AppState, Path(id): Path<String>, q: Params, kind: Kind) -> ApiResult {
    crate::config::Component::require(&app.engine.db, kind, &id)?;
    let rows = app.engine.db.rows(
        "SELECT data FROM runs WHERE kind=?1 AND component_id=?2 AND (?3 IS NULL OR session_id=?3) AND (?4 IS NULL OR status=?4) ORDER BY created_at DESC, rowid DESC LIMIT 100",
        &[json!(kind.as_str()), json!(id), json!(wanted(&q, "session_id")), json!(wanted(&q, "status"))],
    )?;
    Ok(Json(rows.iter().map(|r| engine::public(&app.engine.db, &crate::db::parse(util::str_of(r, "data")))).collect()))
}

async fn proceed(State(app): AppState, Path((id, run)): Path<(String, String)>, form: Form, kind: Kind) -> ApiResult<Response> {
    owned(&app, kind, &id, &run)?;
    let tools: Value = match form.fields.get("tools") {
        None | Some(Value::Null) => json!([]),
        Some(Value::String(s)) if s.trim().is_empty() => json!([]),
        Some(Value::String(s)) => serde_json::from_str(s).map_err(|_| ApiError::bad("Invalid JSON in tools field"))?,
        Some(v) => v.clone(),
    };
    let mut decided = engine::Decisions::new();
    for t in tools.as_array().ok_or_else(|| ApiError::bad("tools must be a list"))? {
        // A call without an explicit answer stays undecided; it is never taken as approved.
        if let (Some(call), Some(ok)) = (t["tool_call_id"].as_str(), t["confirmed"].as_bool()) {
            decided.insert(call.to_owned(), (ok, util::opt_str(t, "confirmation_note")));
        }
    }
    let started = app.engine.resume(&run, decided)?;
    respond(&app, started, form.flag("stream", true)).await
}

async fn cancel(State(app): AppState, Path((id, run)): Path<(String, String)>, kind: Kind) -> ApiResult {
    owned(&app, kind, &id, &run)?;
    app.engine.cancel(&run)?;
    Ok(Json(json!({})))
}

// ---- approvals --------------------------------------------------------------------------------

fn with_run_status(app: &App, mut a: Value) -> Value {
    if let Ok(Some(r)) = app.engine.db.run_row(util::str_of(&a, "run_id")) {
        a["run_status"] = r["status"].clone();
    }
    a
}

async fn approvals(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 100)?;
    let mut filters = Vec::new();
    for key in ["status", "run_id", "session_id", "agent_id", "user_id"] {
        filters.extend(wanted(&q, key).map(|v| (key, json!(v))));
    }
    let (rows, total) = app.engine.db.list("approval", Query { filters, limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows.into_iter().map(|a| with_run_status(&app, a)).collect(), total, page, limit)))
}

async fn approval_count(State(app): AppState) -> ApiResult {
    let q = Query { filters: vec![("status", json!("pending"))], limit: 1, ..Default::default() };
    Ok(Json(json!({"count": app.engine.db.list("approval", q)?.1})))
}

fn find(app: &App, id: &str) -> Result<Value, ApiError> {
    app.engine.db.get("approval", id)?.ok_or_else(|| ApiError::not_found("Approval"))
}

async fn approval(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(with_run_status(&app, find(&app, &id)?)))
}

async fn approval_status(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    let a = with_run_status(&app, find(&app, &id)?);
    Ok(Json(json!({"approval_id": id, "status": a["status"], "run_id": a["run_id"], "run_status": a["run_status"], "resolved_at": a["resolved_at"], "resolved_by": a["resolved_by"]})))
}

async fn resolve(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    let status = util::str_of(&body, "status");
    if !["approved", "rejected"].contains(&status) {
        return Err(ApiError::invalid("status must be approved or rejected"));
    }
    find(&app, &id)?;
    let doc = app.engine.db.update::<ApiError>("approval", &id, |a| {
        if a["status"] != "pending" {
            return Err(ApiError::conflict(format!("This approval is already {}", util::str_of(a, "status"))));
        }
        a["status"] = json!(status);
        a["resolved_by"] = body["resolved_by"].clone();
        a["resolution_data"] = body["resolution_data"].clone();
        a["resolved_at"] = json!(util::now());
        a["updated_at"] = json!(util::now());
        Ok(())
    })?;
    Ok(Json(with_run_status(&app, doc.unwrap_or_default())))
}

async fn delete_approval(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    if find(&app, &id)?["status"] == "pending" {
        return Err(ApiError::conflict("Approve or reject this before deleting it"));
    }
    app.engine.db.delete("approval", &id)?;
    Ok(no_content())
}
