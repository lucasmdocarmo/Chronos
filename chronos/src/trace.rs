//! Spans: a record of what each run did, when, and for how long.
use crate::{db::Db, util};
use serde_json::{Value, json};

#[derive(Clone)]
pub struct Span {
    pub id: String,
    pub trace_id: String,
    parent: Option<String>,
    name: String,
    kind: &'static str,
    start: f64,
    input: Option<String>,
    run: Value,
}

impl Span {
    /// `run` holds the ids that tie the span to its run: run_id, session_id, user_id, kind, component_id.
    pub fn start(trace: &str, parent: Option<&str>, name: String, kind: &'static str, input: Option<String>, run: Value) -> Self {
        Self {
            id: util::new_id().replace('-', "")[..16].to_owned(),
            trace_id: trace.into(),
            parent: parent.map(str::to_owned),
            name,
            kind,
            start: util::now_f(),
            input,
            run,
        }
    }

    /// Continues a span that was written before a pause.
    pub fn resumed(mut self, id: &str, start: f64) -> Self {
        self.id = id.into();
        self.start = start;
        self
    }

    pub fn started(&self) -> f64 {
        self.start
    }

    pub fn end(&self, db: &Db, output: Option<&str>, error: Option<&str>, metadata: Value) {
        let r = &self.run;
        let saved = db.exec(
            "INSERT OR REPLACE INTO spans(id,trace_id,parent_id,name,type,start,end,status,input,output,error,metadata,run_id,session_id,user_id,component_kind,component_id)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
            &[
                json!(self.id), json!(self.trace_id), json!(self.parent), json!(self.name), json!(self.kind),
                json!(self.start), json!(util::now_f()), json!(if error.is_some() { "ERROR" } else { "OK" }),
                json!(self.input.as_deref().map(|s| util::clip(s, 20_000))), json!(output.map(|s| util::clip(s, 20_000))), json!(error),
                if metadata.is_null() { Value::Null } else { json!(metadata.to_string()) },
                r["run_id"].clone(), r["session_id"].clone(), r["user_id"].clone(), r["kind"].clone(), r["component_id"].clone(),
            ],
        );
        if let Err(e) = saved {
            tracing::warn!("could not save a trace span: {e}");
        }
    }
}

fn duration(row: &Value) -> String {
    let ms = (row["end"].as_f64().unwrap_or(0.0) - row["start"].as_f64().unwrap_or(0.0)).max(0.0) * 1000.0;
    if ms >= 1000.0 { format!("{:.2}s", ms / 1000.0) } else { format!("{ms:.0}ms") }
}

fn summary(row: &Value) -> Value {
    let mut v = json!({
        "trace_id": row["trace_id"], "name": row["name"], "status": row["status"], "duration": duration(row),
        "start_time": util::iso_f(row["start"].as_f64().unwrap_or(0.0)), "end_time": util::iso_f(row["end"].as_f64().unwrap_or(0.0)),
        "total_spans": row["total_spans"], "error_count": row["error_count"], "input": row["input"],
        "run_id": row["run_id"], "session_id": row["session_id"], "user_id": row["user_id"],
        "created_at": util::iso_f(row["start"].as_f64().unwrap_or(0.0)),
    });
    if let Some(kind) = row["component_kind"].as_str() {
        v[format!("{kind}_id")] = row["component_id"].clone();
    }
    util::drop_nulls(v)
}

const ROOTS: &str = "SELECT s.*, (SELECT count(*) FROM spans x WHERE x.trace_id=s.trace_id) AS total_spans,
    (SELECT count(*) FROM spans x WHERE x.trace_id=s.trace_id AND x.status='ERROR') AS error_count FROM spans s WHERE s.parent_id IS NULL";

pub fn list(db: &Db, filters: &[(&str, String)], limit: i64, page: i64) -> crate::db::Result<Value> {
    let mut clause = String::new();
    let mut args = Vec::new();
    for (column, value) in filters {
        clause += &format!(" AND s.{column}=?");
        args.push(json!(value));
    }
    let total = db.count(&format!("SELECT count(*) FROM spans s WHERE s.parent_id IS NULL{clause}"), &args)?;
    args.extend([json!(limit), json!((page - 1) * limit)]);
    let rows = db.rows(&format!("{ROOTS}{clause} ORDER BY s.start DESC LIMIT ? OFFSET ?"), &args)?;
    Ok(util::page(rows.iter().map(summary).collect(), total, page, limit))
}

pub fn detail(db: &Db, trace: &str) -> crate::db::Result<Option<Value>> {
    let Some(root) = db.rows(&format!("{ROOTS} AND s.trace_id=?1"), &[json!(trace)])?.pop() else { return Ok(None) };
    let rows = db.rows("SELECT * FROM spans WHERE trace_id=?1 ORDER BY start, rowid", &[json!(trace)])?;
    let mut out = summary(&root);
    out["output"] = root["output"].clone();
    out["error"] = root["error"].clone();
    out["tree"] = json!([node(&root, &rows)]);
    Ok(Some(util::drop_nulls(out)))
}

fn node(row: &Value, rows: &[Value]) -> Value {
    let children: Vec<Value> = rows.iter().filter(|r| r["parent_id"] == row["id"] && r["id"] != row["id"]).map(|r| node(r, rows)).collect();
    util::drop_nulls(json!({
        "id": row["id"], "name": row["name"], "type": row["type"], "duration": duration(row),
        "start_time": util::iso_f(row["start"].as_f64().unwrap_or(0.0)), "end_time": util::iso_f(row["end"].as_f64().unwrap_or(0.0)),
        "status": row["status"], "input": row["input"], "output": row["output"], "error": row["error"],
        "metadata": row["metadata"].as_str().map(crate::db::parse),
        "spans": if children.is_empty() { Value::Null } else { json!(children) },
    }))
}
