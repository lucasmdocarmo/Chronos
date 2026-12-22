//! Cron schedules. A schedule names one of Chronos' own run endpoints and the message to send there.
use crate::{
    config::Kind,
    db::{Db, Query},
    engine::{Engine, RunOptions, Started},
    error::ApiError,
    goals, util,
};
use chrono::{TimeZone, Utc};
use croner::Cron;
use serde_json::{Value, json};
use std::{str::FromStr, sync::Arc, time::Duration};

pub fn next_run(cron: &str, timezone: &str) -> Result<i64, ApiError> {
    let bad = || ApiError::invalid(format!("Invalid cron expression: {cron}"));
    if cron.split_whitespace().count() != 5 {
        return Err(bad());
    }
    let tz: chrono_tz::Tz = timezone.parse().map_err(|_| ApiError::invalid(format!("Invalid timezone: {timezone}")))?;
    let schedule = Cron::from_str(cron).map_err(|_| bad())?;
    let from = tz.from_utc_datetime(&Utc::now().naive_utc());
    Ok(schedule.find_next_occurrence(&from, false).map_err(|_| bad())?.timestamp())
}

enum Target {
    Run(Kind, String),
    Task(String),
}

fn target(endpoint: &str) -> Option<Target> {
    let parts: Vec<&str> = endpoint.trim_matches('/').split('/').collect();
    match parts.as_slice() {
        ["agents", id, "runs"] => Some(Target::Run(Kind::Agent, (*id).into())),
        ["teams", id, "runs"] => Some(Target::Run(Kind::Team, (*id).into())),
        ["workflows", id, "runs"] => Some(Target::Run(Kind::Workflow, (*id).into())),
        ["company", "tasks", id, "runs"] => Some(Target::Task((*id).into())),
        _ => None,
    }
}

pub fn build(db: &Db, body: &Value, existing: Option<&Value>) -> Result<Value, ApiError> {
    let mut doc = existing.cloned().unwrap_or_else(|| {
        json!({"id": util::new_id(), "user_id": null, "name": null, "description": null, "method": "POST", "endpoint": null, "payload": null,
               "cron": null, "cron_expr": null, "timezone": "UTC", "timeout_seconds": 3600, "max_retries": 0, "retry_delay_seconds": 60, "enabled": true,
               "next_run_at": null, "managed_by": null, "target_type": null, "target_id": null, "disabled_reason": null, "created_at": util::now(), "updated_at": null})
    });
    if existing.is_none() {
        for field in ["name", "endpoint"] {
            if util::str_of(body, field).trim().is_empty() {
                return Err(ApiError::missing(field, body.clone()));
            }
        }
    } else {
        doc["updated_at"] = json!(util::now());
    }
    for field in ["name", "description", "endpoint", "payload", "timezone", "timeout_seconds", "max_retries", "retry_delay_seconds"] {
        if let Some(v) = body.get(field) {
            doc[field] = v.clone();
        }
    }
    let in_range = |field: &str, low: i64, high: i64| match doc[field].as_i64() {
        Some(n) if (low..=high).contains(&n) => Ok(()),
        _ => Err(ApiError::invalid(format!("{field} must be from {low} to {high}"))),
    };
    in_range("timeout_seconds", 1, 86_400)?;
    in_range("max_retries", 0, 10)?;
    in_range("retry_delay_seconds", 1, 3600)?;
    if let Some(cron) = body["cron"].as_str().or(body["cron_expr"].as_str()) {
        doc["cron"] = json!(cron);
        doc["cron_expr"] = json!(cron);
    }
    let name = util::str_of(&doc, "name").to_owned();
    let (same, _) = db.list("schedule", Query { filters: vec![("name", json!(name))], ..Default::default() })?;
    if same.iter().any(|s| s["id"] != doc["id"]) {
        return Err(ApiError::conflict(format!("Schedule with name '{name}' already exists")));
    }
    match target(util::str_of(&doc, "endpoint")) {
        None => return Err(ApiError::invalid("endpoint must be /agents/{id}/runs, /teams/{id}/runs, /workflows/{id}/runs or /company/tasks/{id}/runs")),
        Some(Target::Run(kind, id)) => {
            crate::config::Component::require(db, kind, &id)?;
            if util::str_of(&doc["payload"], "message").trim().is_empty() {
                return Err(ApiError::invalid("payload.message must hold the message to send"));
            }
        }
        Some(Target::Task(id)) => {
            goals::task(db, &id)?;
        }
    }
    doc["next_run_at"] = json!(next_run(util::str_of(&doc, "cron"), util::str_of(&doc, "timezone"))?);
    Ok(doc)
}

fn launch(engine: &Arc<Engine>, schedule: &Value) -> Result<Started, ApiError> {
    match target(util::str_of(schedule, "endpoint")) {
        Some(Target::Task(id)) => goals::start(engine, &id, None),
        Some(Target::Run(kind, id)) => {
            let p = &schedule["payload"];
            let options = RunOptions { session_id: util::opt_str(p, "session_id"), user_id: util::opt_str(p, "user_id"), task_id: None };
            engine.start(kind, &id, util::str_of(p, "message").to_owned(), options)
        }
        None => Err(ApiError::invalid("The schedule's endpoint cannot be run")),
    }
}

/// Runs a schedule once, with its retries, and records each attempt.
pub async fn fire(engine: Arc<Engine>, schedule: Value) {
    let retries = schedule["max_retries"].as_i64().unwrap_or(0);
    let timeout = Duration::from_secs(schedule["timeout_seconds"].as_u64().unwrap_or(3600));
    for attempt in 1..=retries + 1 {
        let id = util::new_id();
        let mut row = json!({"id": id, "schedule_id": schedule["id"], "attempt": attempt, "triggered_at": util::now(), "completed_at": null,
                             "status": "running", "status_code": null, "run_id": null, "session_id": null, "error": null, "created_at": util::now()});
        let _ = engine.db.put("schedule_run", &id, &row);
        let error = match launch(&engine, &schedule) {
            Err(e) => {
                row["status_code"] = json!(e.0.as_u16());
                Some(e.text())
            }
            Ok(started) => {
                row["run_id"] = json!(started.run_id);
                row["session_id"] = json!(started.session_id);
                let _ = engine.db.put("schedule_run", &id, &row);
                match tokio::time::timeout(timeout, started.done).await {
                    Err(_) => {
                        let _ = engine.cancel(&started.run_id);
                        Some(format!("Stopped after {} seconds", timeout.as_secs()))
                    }
                    Ok(Err(_)) => Some("The run ended unexpectedly".into()),
                    Ok(Ok(run)) => {
                        row["status_code"] = json!(200);
                        match util::str_of(&run, "status") {
                            "ERROR" | "CANCELLED" => Some(util::str_of(&run, "content").to_owned()),
                            s => {
                                row["status"] = json!(if s == "PAUSED" { "paused" } else { "success" });
                                None
                            }
                        }
                    }
                }
            }
        };
        row["completed_at"] = json!(util::now());
        if let Some(e) = &error {
            row["status"] = json!("failed");
            row["error"] = json!(util::clip(e, 1000));
        }
        let _ = engine.db.put("schedule_run", &id, &row);
        if error.is_none() || attempt > retries {
            return;
        }
        tokio::time::sleep(Duration::from_secs(schedule["retry_delay_seconds"].as_u64().unwrap_or(60))).await;
    }
}

/// Takes the schedules that are due. Each is moved to its next time before it runs, so a slow run is
/// not started again, and time missed while Chronos was off is made up for by a single run.
fn claim(db: &Db) -> Result<Vec<Value>, ApiError> {
    let mut due = Vec::new();
    for s in db.list("schedule", Query { filters: vec![("enabled", json!(true))], ..Default::default() })?.0 {
        if s["next_run_at"].as_i64().is_none_or(|t| t > util::now()) {
            continue;
        }
        let moved = db.update::<ApiError>("schedule", util::str_of(&s, "id"), |d| {
            d["next_run_at"] = json!(next_run(util::str_of(d, "cron"), util::str_of(d, "timezone"))?);
            Ok(())
        });
        // One broken schedule must not hold up the others.
        match moved {
            Ok(_) => due.push(s),
            Err(e) => tracing::error!("schedule {}: {}", util::str_of(&s, "name"), e.text()),
        }
    }
    Ok(due)
}

pub async fn poll(engine: Arc<Engine>) {
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tick.tick().await;
        match claim(&engine.db) {
            Ok(due) => {
                for s in due {
                    tracing::info!("running schedule {}", util::str_of(&s, "name"));
                    tokio::spawn(fire(engine.clone(), s));
                }
            }
            Err(e) => tracing::error!("scheduler: {}", e.text()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_is_checked_and_uses_the_time_zone() {
        assert!(next_run("nope", "UTC").is_err());
        assert!(next_run("* * * * * *", "UTC").is_err());
        assert!(next_run("0 3 * * *", "Mars/Base").is_err());
        let utc = next_run("0 3 * * *", "UTC").unwrap();
        let tokyo = next_run("0 3 * * *", "Asia/Tokyo").unwrap();
        assert!(utc > util::now());
        assert_eq!((utc - tokyo).rem_euclid(86_400), 9 * 3600);
    }

    #[test]
    fn only_run_endpoints_are_targets() {
        assert!(target("/agents/a/runs").is_some());
        assert!(target("/company/tasks/t/runs").is_some());
        assert!(target("/memories").is_none());
        assert!(target("http://example.com/agents/a/runs").is_none());
    }
}
