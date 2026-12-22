//! Health, configuration, and the agents, teams and workflows themselves.
use super::*;
use crate::{
    config::{self, Component, Kind},
    db::Query,
    error::ApiResult,
    models, tools,
};
use axum::{Json, extract::Path, routing::get};

pub fn routes() -> Router<Arc<App>> {
    Router::new()
        .route("/health", get(health))
        .route("/info", get(about))
        .route("/config", get(configuration))
        .route("/models", get(model_list))
        .route("/registry", get(registry))
        .route("/agents", get(|s| listing(s, Kind::Agent)))
        .route("/teams", get(|s| listing(s, Kind::Team)))
        .route("/workflows", get(|s| listing(s, Kind::Workflow)))
        .route("/agents/{id}", get(|s, p| one(s, p, Kind::Agent)))
        .route("/teams/{id}", get(|s, p| one(s, p, Kind::Team)))
        .route("/workflows/{id}", get(|s, p| one(s, p, Kind::Workflow)))
        .route("/components", get(list).post(create))
        .route("/components/{id}", get(read).patch(update).delete(remove))
        .route("/components/{id}/configs", get(versions).post(add_version))
        .route("/components/{id}/configs/current", get(current))
        .route("/components/{id}/configs/{version}", get(version))
        .route("/components/{id}/configs/{version}/set-current", axum::routing::post(set_current))
}

async fn health(State(app): AppState) -> Json<Value> {
    Json(json!({"status": "ok", "instantiated_at": util::iso(app.started)}))
}

async fn about(State(app): AppState) -> ApiResult {
    let db = &app.engine.db;
    let mut v = info(&app);
    for (key, kind) in [("agent_count", Kind::Agent), ("team_count", Kind::Team), ("workflow_count", Kind::Workflow)] {
        v[key] = json!(Component::all(db, kind)?.len());
    }
    v["os_version"] = json!(env!("CARGO_PKG_VERSION"));
    v["mcp"] = json!({"enabled": false, "path": null, "oauth": null, "tool_run_endpoint": false});
    v["auth_mode"] = json!(if app.key.is_some() { "security_key" } else { "none" });
    v["user_isolation"] = json!(false);
    v["data_path"] = json!(app.data.display().to_string());
    Ok(Json(v))
}

async fn configuration(State(app): AppState) -> ApiResult {
    let db = &app.engine.db;
    let mut used: Vec<Value> = Vec::new();
    let mut lists = json!({});
    for kind in [Kind::Agent, Kind::Team, Kind::Workflow] {
        let all = Component::all(db, kind)?;
        for c in all.iter().filter(|c| c.kind != Kind::Workflow) {
            let m = c.model();
            let m = json!({"id": m.id, "provider": m.provider});
            if !used.contains(&m) {
                used.push(m);
            }
        }
        lists[kind.as_str()] = all.iter().map(|c| util::drop_nulls(json!({"id": c.id, "name": c.name, "description": c.description, "db_id": "chronos"}))).collect();
    }
    let section = |table: &str| json!({"dbs": [{"db_id": "chronos", "domain_config": {"display_name": "chronos"}, "tables": [table]}]});
    let mut knowledge = section("chunks");
    knowledge["enabled"] = json!(true);
    knowledge["knowledge_instances"] = json!([]);
    let mut traces = section("spans");
    traces["enabled"] = json!(true);
    Ok(Json(json!({
        "os_id": "chronos", "name": "Chronos", "available_models": used, "os_database": "chronos", "databases": ["chronos"],
        "session": section("sessions"), "metrics": section("runs"), "memory": section("docs"), "company": section("docs"), "evals": section("docs"),
        "knowledge": knowledge, "traces": traces, "queue": {"durable": false}, "interfaces": [],
        "agents": lists["agent"], "teams": lists["team"], "workflows": lists["workflow"],
    })))
}

async fn model_list() -> Json<Value> {
    Json(json!({"default": models::default_model(), "providers": models::providers()}))
}

async fn registry(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut all: Vec<Value> = Vec::new();
    for (name, about) in tools::TOOLKITS {
        let functions: Vec<Value> = tools::toolkit(name)
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "parameters": t.parameters, "requires_confirmation": t.requires_confirmation}))
            .collect();
        all.push(json!({"name": name, "type": "toolkit", "id": name, "description": about, "metadata": {"functions": functions}, "sandboxed": false}));
    }
    for p in models::providers().iter().filter(|p| p["configured"] == true) {
        for m in p["models"].as_array().into_iter().flatten() {
            all.push(json!({"name": m, "type": "model", "id": m, "metadata": {"provider": p["name"]}, "sandboxed": false}));
        }
    }
    for kind in [Kind::Agent, Kind::Team, Kind::Workflow] {
        for c in Component::all(&app.engine.db, kind)? {
            all.push(util::drop_nulls(json!({"name": c.name, "type": kind.as_str(), "id": c.id, "description": c.description, "metadata": {"id": c.id}, "sandboxed": false})));
        }
    }
    if let Some(t) = wanted(&q, "resource_type") {
        all.retain(|x| x["type"] == t);
    }
    if let Some(n) = wanted(&q, "name") {
        all.retain(|x| util::str_of(x, "name").to_lowercase().contains(&n.to_lowercase()));
    }
    let total = all.len() as i64;
    let rows = all.into_iter().skip(((page - 1) * limit) as usize).take(limit as usize).collect();
    Ok(Json(util::page(rows, total, page, limit)))
}

async fn listing(State(app): AppState, kind: Kind) -> ApiResult {
    let db = &app.engine.db;
    Ok(Json(Component::all(db, kind)?.iter().map(|c| c.describe(db)).collect()))
}

async fn one(State(app): AppState, Path(id): Path<String>, kind: Kind) -> ApiResult {
    Ok(Json(Component::require(&app.engine.db, kind, &id)?.describe(&app.engine.db)))
}

// ---- saved, versioned components --------------------------------------------------------------

fn shown(doc: Value) -> Value {
    util::drop_nulls(doc)
}

fn live(app: &App, id: &str) -> Result<Value, ApiError> {
    app.engine.db.get("component", id)?.filter(|c| c["deleted_at"].is_null()).ok_or_else(|| ApiError::not_found("Component"))
}

async fn list(State(app): AppState, q: Params) -> ApiResult {
    let (page, limit) = paging(&q, 20)?;
    let mut filters = vec![("deleted_at", Value::Null)];
    filters.extend(wanted(&q, "component_type").map(|t| ("component_type", json!(t))));
    let (rows, total) = app.engine.db.list("component", Query { filters, limit, offset: (page - 1) * limit, ..Default::default() })?;
    Ok(Json(util::page(rows.into_iter().map(shown).collect(), total, page, limit)))
}

/// Saves a new component. Also used to add the starter agents on first launch.
pub fn save_new(db: &crate::db::Db, body: &Value) -> Result<Value, ApiError> {
    for f in ["name", "component_type"] {
        if util::str_of(body, f).trim().is_empty() {
            return Err(ApiError::missing(f, body.clone()));
        }
    }
    let kind = Kind::parse(util::str_of(body, "component_type")).ok_or_else(|| ApiError::invalid("component_type must be agent, team or workflow"))?;
    let id = util::opt_str(body, "component_id").map_or_else(|| util::slug(util::str_of(body, "name")), |s| util::slug(&s));
    if db.get("component", &id)?.is_some_and(|c| c["deleted_at"].is_null()) {
        return Err(ApiError::conflict(format!("Component {id} already exists")));
    }
    let settings = if body["config"].is_object() { body["config"].clone() } else { json!({}) };
    config::validate(db, kind, &id, &settings)?;
    // Reusing the id of a deleted component starts again after its last version.
    let version = newest(db, &id)? + 1;
    let t = util::now();
    let doc = json!({"component_id": id, "component_type": kind.as_str(), "name": body["name"], "description": body["description"],
                     "current_version": version, "metadata": body["metadata"], "created_at": t, "updated_at": null, "deleted_at": null});
    put_version(db, &id, version, &settings, body)?;
    db.put("component", &id, &doc)?;
    Ok(shown(doc))
}

fn put_version(db: &crate::db::Db, id: &str, version: i64, settings: &Value, body: &Value) -> Result<Value, ApiError> {
    let doc = json!({"component_id": id, "version": version, "label": body["label"], "stage": body["stage"].as_str().unwrap_or("published"),
                     "config": settings, "notes": body["notes"], "created_at": util::now()});
    db.put("component_config", &format!("{id}@{version}"), &doc)?;
    Ok(shown(doc))
}

fn newest(db: &crate::db::Db, id: &str) -> Result<i64, ApiError> {
    let q = Query { filters: vec![("component_id", json!(id))], sort: Some("version"), limit: 1, ..Default::default() };
    Ok(db.list("component_config", q)?.0.first().and_then(|v| v["version"].as_i64()).unwrap_or(0))
}

async fn create(State(app): AppState, Body(body): Body) -> ApiResult<Response> {
    Ok((StatusCode::CREATED, Json(save_new(&app.engine.db, &body)?)).into_response())
}

async fn read(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    Ok(Json(shown(live(&app, &id)?)))
}

async fn update(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult {
    live(&app, &id)?;
    if body.get("name").is_some() && util::str_of(&body, "name").trim().is_empty() {
        return Err(ApiError::invalid("name must be non-empty text"));
    }
    let doc = app.engine.db.update::<ApiError>("component", &id, |c| {
        for k in ["name", "description", "metadata"] {
            if let Some(v) = body.get(k) {
                c[k] = v.clone();
            }
        }
        c["updated_at"] = json!(util::now());
        Ok(())
    })?;
    Ok(Json(shown(doc.unwrap_or_default())))
}

async fn remove(State(app): AppState, Path(id): Path<String>) -> ApiResult<Response> {
    let db = &app.engine.db;
    live(&app, &id)?;
    for c in Component::all(db, Kind::Team)? {
        if c.id != id && c.llm().members.contains(&id) {
            return Err(ApiError::conflict(format!("The team {} uses this. Remove it from the team first.", c.name)));
        }
    }
    for c in Component::all(db, Kind::Workflow)? {
        if let config::Config::Workflow(w) = &c.config
            && c.id != id
            && uses(&w.steps, &id)
        {
            return Err(ApiError::conflict(format!("The workflow {} uses this. Remove it from the workflow first.", c.name)));
        }
    }
    let busy = db.count("SELECT count(*) FROM runs WHERE component_id=?1 AND status IN ('RUNNING','PENDING','PAUSED')", &[json!(id)])?;
    if busy > 0 {
        return Err(ApiError::conflict("This has a run that is active or waiting for approval. Finish or stop that run first."));
    }
    db.update::<ApiError>("component", &id, |c| {
        c["deleted_at"] = json!(util::now());
        Ok(())
    })?;
    Ok(no_content())
}

fn uses(steps: &[config::Step], id: &str) -> bool {
    use config::Step as S;
    steps.iter().any(|s| match s {
        S::Step { agent, team, .. } => agent.as_deref() == Some(id) || team.as_deref() == Some(id),
        S::Parallel { steps, .. } | S::Condition { steps, .. } | S::Loop { steps, .. } => uses(steps, id),
    })
}

async fn versions(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    live(&app, &id)?;
    let q = Query { filters: vec![("component_id", json!(id))], sort: Some("version"), ..Default::default() };
    Ok(Json(app.engine.db.list("component_config", q)?.0.into_iter().map(shown).collect()))
}

async fn add_version(State(app): AppState, Path(id): Path<String>, Body(body): Body) -> ApiResult<Response> {
    let db = &app.engine.db;
    let doc = live(&app, &id)?;
    if !body["config"].is_object() {
        return Err(ApiError::missing("config", body.clone()));
    }
    let kind = Kind::parse(util::str_of(&doc, "component_type")).ok_or_else(|| ApiError::not_found("Component"))?;
    config::validate(db, kind, &id, &body["config"])?;
    let version = newest(db, &id)? + 1;
    let saved = put_version(db, &id, version, &body["config"], &body)?;
    if body["set_current"].as_bool().unwrap_or(true) {
        make_current(&app, &id, version)?;
    }
    Ok((StatusCode::CREATED, Json(saved)).into_response())
}

fn make_current(app: &App, id: &str, version: i64) -> Result<Value, ApiError> {
    let doc = app.engine.db.update::<ApiError>("component", id, |c| {
        c["current_version"] = json!(version);
        c["updated_at"] = json!(util::now());
        Ok(())
    })?;
    Ok(shown(doc.unwrap_or_default()))
}

fn saved_version(app: &App, id: &str, version: i64) -> Result<Value, ApiError> {
    live(app, id)?;
    app.engine.db.get("component_config", &format!("{id}@{version}"))?.map(shown).ok_or_else(|| ApiError::not_found("Config"))
}

async fn current(State(app): AppState, Path(id): Path<String>) -> ApiResult {
    let v = live(&app, &id)?["current_version"].as_i64().unwrap_or(0);
    Ok(Json(saved_version(&app, &id, v)?))
}

async fn version(State(app): AppState, Path((id, v)): Path<(String, i64)>) -> ApiResult {
    Ok(Json(saved_version(&app, &id, v)?))
}

async fn set_current(State(app): AppState, Path((id, v)): Path<(String, i64)>) -> ApiResult {
    let saved = saved_version(&app, &id, v)?;
    let kind = Kind::parse(util::str_of(&live(&app, &id)?, "component_type")).ok_or_else(|| ApiError::not_found("Component"))?;
    // An older version may name an agent that has since been deleted.
    config::validate(&app.engine.db, kind, &id, &saved["config"])?;
    Ok(Json(make_current(&app, &id, v)?))
}
