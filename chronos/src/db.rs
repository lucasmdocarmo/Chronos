//! SQLite storage. Sessions, runs and spans have their own tables because they are queried and
//! aggregated; everything else is a JSON document in `docs`, addressed by kind and id.
use rusqlite::{
    Connection, OptionalExtension, params, params_from_iter,
    types::Value as Sql,
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Mutex, MutexGuard},
};

use crate::util::now;

pub type Result<T> = rusqlite::Result<T>;

pub struct Db {
    conn: Mutex<Connection>,
}

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS docs(
  kind TEXT NOT NULL, id TEXT NOT NULL, data TEXT NOT NULL,
  created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL,
  PRIMARY KEY(kind, id));
CREATE INDEX IF NOT EXISTS docs_created ON docs(kind, created_at);
CREATE TABLE IF NOT EXISTS sessions(
  id TEXT PRIMARY KEY, type TEXT NOT NULL, component_id TEXT, user_id TEXT, name TEXT,
  state TEXT NOT NULL DEFAULT '{}', metadata TEXT, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS sessions_updated ON sessions(updated_at);
CREATE TABLE IF NOT EXISTS runs(
  id TEXT PRIMARY KEY, session_id TEXT NOT NULL, kind TEXT NOT NULL, component_id TEXT NOT NULL,
  user_id TEXT, parent_run_id TEXT, status TEXT NOT NULL, model TEXT, provider TEXT,
  input_tokens INTEGER NOT NULL DEFAULT 0, output_tokens INTEGER NOT NULL DEFAULT 0,
  duration REAL, ttft REAL, data TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS runs_session ON runs(session_id, created_at);
CREATE INDEX IF NOT EXISTS runs_parent ON runs(parent_run_id);
CREATE INDEX IF NOT EXISTS runs_created ON runs(created_at);
CREATE TABLE IF NOT EXISTS spans(
  id TEXT PRIMARY KEY, trace_id TEXT NOT NULL, parent_id TEXT, name TEXT NOT NULL, type TEXT NOT NULL,
  start REAL NOT NULL, end REAL, status TEXT NOT NULL, input TEXT, output TEXT, error TEXT, metadata TEXT,
  run_id TEXT, session_id TEXT, user_id TEXT, component_kind TEXT, component_id TEXT);
CREATE INDEX IF NOT EXISTS spans_trace ON spans(trace_id);
CREATE INDEX IF NOT EXISTS spans_root ON spans(parent_id, start);
CREATE INDEX IF NOT EXISTS spans_session ON spans(session_id);
CREATE VIRTUAL TABLE IF NOT EXISTS chunks USING fts5(
  content, content_id UNINDEXED, name UNINDEXED, position UNINDEXED, tokenize='porter unicode61');
"#;

fn sql(v: &Value) -> Sql {
    match v {
        Value::Null => Sql::Null,
        Value::Bool(b) => Sql::Integer(*b as i64),
        Value::Number(n) => n
            .as_i64()
            .map(Sql::Integer)
            .unwrap_or_else(|| Sql::Real(n.as_f64().unwrap_or(0.0))),
        Value::String(s) => Sql::Text(s.clone()),
        other => Sql::Text(other.to_string()),
    }
}

fn from_sql(v: rusqlite::types::ValueRef<'_>) -> Value {
    use rusqlite::types::ValueRef as R;
    match v {
        R::Null => Value::Null,
        R::Integer(i) => json!(i),
        R::Real(f) => json!(f),
        R::Text(t) => Value::String(String::from_utf8_lossy(t).into_owned()),
        R::Blob(_) => Value::Null,
    }
}

pub fn parse(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or(Value::Null)
}

/// How to list documents of one kind. `filters` compare a top-level JSON field for equality; a
/// null value matches documents where the field is null or absent.
#[derive(Default)]
pub struct Query<'a> {
    pub filters: Vec<(&'a str, Value)>,
    pub contains: Option<(&'a str, String)>,
    pub sort: Option<&'a str>,
    pub ascending: bool,
    pub limit: i64,
    pub offset: i64,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn: Mutex::new(conn) })
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(SCHEMA).unwrap();
        Self { conn: Mutex::new(conn) }
    }

    pub fn conn(&self) -> MutexGuard<'_, Connection> {
        self.conn.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs a query and returns each row as a JSON object keyed by column name.
    pub fn rows(&self, query: &str, args: &[Value]) -> Result<Vec<Value>> {
        let conn = self.conn();
        let mut stmt = conn.prepare_cached(query)?;
        let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
        let rows = stmt.query_map(params_from_iter(args.iter().map(sql)), |row| {
            let mut map = serde_json::Map::new();
            for (i, name) in names.iter().enumerate() {
                map.insert(name.clone(), from_sql(row.get_ref(i)?));
            }
            Ok(Value::Object(map))
        })?;
        rows.collect()
    }

    pub fn exec(&self, query: &str, args: &[Value]) -> Result<usize> {
        self.conn()
            .prepare_cached(query)?
            .execute(params_from_iter(args.iter().map(sql)))
    }

    pub fn count(&self, query: &str, args: &[Value]) -> Result<i64> {
        self.conn()
            .prepare_cached(query)?
            .query_row(params_from_iter(args.iter().map(sql)), |r| r.get(0))
    }

    // ---- documents -------------------------------------------------------------------------

    pub fn put(&self, kind: &str, id: &str, data: &Value) -> Result<()> {
        let t = now();
        self.exec(
            "INSERT INTO docs(kind,id,data,created_at,updated_at) VALUES(?1,?2,?3,?4,?4)
             ON CONFLICT(kind,id) DO UPDATE SET data=excluded.data, updated_at=excluded.updated_at",
            &[json!(kind), json!(id), json!(data.to_string()), json!(t)],
        )?;
        Ok(())
    }

    pub fn get(&self, kind: &str, id: &str) -> Result<Option<Value>> {
        self.conn()
            .prepare_cached("SELECT data FROM docs WHERE kind=?1 AND id=?2")?
            .query_row(params![kind, id], |r| r.get::<_, String>(0))
            .optional()
            .map(|o| o.map(|s| parse(&s)))
    }

    /// Applies `change` to a document while holding the write lock, so two callers cannot both act
    /// on the same old state. `change` returns an error to leave the document as it is.
    pub fn update<E: From<rusqlite::Error>>(
        &self,
        kind: &str,
        id: &str,
        change: impl FnOnce(&mut Value) -> std::result::Result<(), E>,
    ) -> std::result::Result<Option<Value>, E> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        let found: Option<String> = tx
            .query_row("SELECT data FROM docs WHERE kind=?1 AND id=?2", params![kind, id], |r| r.get(0))
            .optional()?;
        let Some(text) = found else { return Ok(None) };
        let mut doc = parse(&text);
        change(&mut doc)?;
        tx.execute(
            "UPDATE docs SET data=?3, updated_at=?4 WHERE kind=?1 AND id=?2",
            params![kind, id, doc.to_string(), now()],
        )?;
        tx.commit()?;
        Ok(Some(doc))
    }

    pub fn delete(&self, kind: &str, id: &str) -> Result<bool> {
        Ok(self.exec("DELETE FROM docs WHERE kind=?1 AND id=?2", &[json!(kind), json!(id)])? > 0)
    }

    pub fn list(&self, kind: &str, q: Query<'_>) -> Result<(Vec<Value>, i64)> {
        let mut clause = String::from("kind=?");
        let mut args = vec![json!(kind)];
        for (field, value) in &q.filters {
            debug_assert!(field.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));
            if value.is_null() {
                clause += &format!(" AND json_extract(data,'$.{field}') IS NULL");
            } else {
                clause += &format!(" AND json_extract(data,'$.{field}')=?");
                args.push(value.clone());
            }
        }
        if let Some((field, text)) = &q.contains {
            clause += &format!(" AND instr(lower(json_extract(data,'$.{field}')), lower(?))>0");
            args.push(json!(text));
        }
        let total = self.count(&format!("SELECT count(*) FROM docs WHERE {clause}"), &args)?;
        let key = match q.sort {
            Some(f) if f.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') => {
                format!("json_extract(data,'$.{f}')")
            }
            _ => "created_at".into(),
        };
        let dir = if q.ascending { "ASC" } else { "DESC" };
        args.push(json!(if q.limit > 0 { q.limit } else { -1 }));
        args.push(json!(q.offset));
        let rows = self.rows(
            &format!("SELECT data FROM docs WHERE {clause} ORDER BY {key} {dir}, rowid {dir} LIMIT ? OFFSET ?"),
            &args,
        )?;
        Ok((rows.iter().map(|r| parse(r["data"].as_str().unwrap_or("null"))).collect(), total))
    }

    pub fn all(&self, kind: &str) -> Result<Vec<Value>> {
        Ok(self.list(kind, Query { ascending: true, ..Default::default() })?.0)
    }

    // ---- sessions and runs -----------------------------------------------------------------

    pub fn ensure_session(&self, id: &str, kind: &str, component: &str, user: Option<&str>, name: &str) -> Result<()> {
        let t = now();
        self.exec(
            "INSERT INTO sessions(id,type,component_id,user_id,name,created_at,updated_at) VALUES(?1,?2,?3,?4,?5,?6,?6)
             ON CONFLICT(id) DO UPDATE SET updated_at=excluded.updated_at, name=coalesce(sessions.name, excluded.name)",
            &[json!(id), json!(kind), json!(component), json!(user), json!(crate::util::clip(name, 80)), json!(t)],
        )?;
        Ok(())
    }

    pub fn session(&self, id: &str) -> Result<Option<Value>> {
        Ok(self.rows("SELECT * FROM sessions WHERE id=?1", &[json!(id)])?.pop())
    }

    /// Inserts or replaces a run from its JSON form, keeping the indexed columns in step.
    pub fn save_run(&self, run: &Value, kind: &str, component: &str) -> Result<()> {
        let m = &run["metrics"];
        self.exec(
            "INSERT INTO runs(id,session_id,kind,component_id,user_id,parent_run_id,status,model,provider,
                input_tokens,output_tokens,duration,ttft,data,created_at,updated_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)
             ON CONFLICT(id) DO UPDATE SET status=excluded.status, model=excluded.model, provider=excluded.provider,
                input_tokens=excluded.input_tokens, output_tokens=excluded.output_tokens, duration=excluded.duration,
                ttft=excluded.ttft, data=excluded.data, updated_at=excluded.updated_at",
            &[
                run["run_id"].clone(),
                run["session_id"].clone(),
                json!(kind),
                json!(component),
                run["user_id"].clone(),
                run["parent_run_id"].clone(),
                run["status"].clone(),
                run["model"].clone(),
                run["model_provider"].clone(),
                json!(m["input_tokens"].as_i64().unwrap_or(0)),
                json!(m["output_tokens"].as_i64().unwrap_or(0)),
                m["duration"].clone(),
                m["time_to_first_token"].clone(),
                json!(run.to_string()),
                run["created_at"].clone(),
                json!(now()),
            ],
        )?;
        Ok(())
    }

    pub fn run(&self, id: &str) -> Result<Option<Value>> {
        Ok(self
            .rows("SELECT data FROM runs WHERE id=?1", &[json!(id)])?
            .pop()
            .map(|r| parse(r["data"].as_str().unwrap_or("null"))))
    }

    /// The indexed columns of a run, without its JSON body.
    pub fn run_row(&self, id: &str) -> Result<Option<Value>> {
        Ok(self
            .rows(
                "SELECT id,session_id,kind,component_id,user_id,parent_run_id,status FROM runs WHERE id=?1",
                &[json!(id)],
            )?
            .pop())
    }

    /// Moves a run from one status to another, only if it is still in the first one.
    pub fn claim_run(&self, id: &str, from: &str, to: &str) -> Result<bool> {
        Ok(self.exec(
            "UPDATE runs SET status=?3, data=json_set(data,'$.status',?3), updated_at=?4 WHERE id=?1 AND status=?2",
            &[json!(id), json!(from), json!(to), json!(now())],
        )? == 1)
    }

    pub fn session_runs(&self, session: &str) -> Result<Vec<Value>> {
        Ok(self
            .rows(
                "SELECT data FROM runs WHERE session_id=?1 AND parent_run_id IS NULL ORDER BY created_at, rowid",
                &[json!(session)],
            )?
            .iter()
            .map(|r| parse(r["data"].as_str().unwrap_or("null")))
            .collect())
    }

    /// Deletes a session and everything that holds its messages: runs, traces and approvals.
    pub fn delete_session(&self, id: &str) -> Result<bool> {
        let mut conn = self.conn();
        let tx = conn.transaction()?;
        tx.execute("DELETE FROM runs WHERE session_id=?1", [id])?;
        tx.execute("DELETE FROM spans WHERE session_id=?1", [id])?;
        tx.execute("DELETE FROM docs WHERE kind='approval' AND json_extract(data,'$.session_id')=?1", [id])?;
        let found = tx.execute("DELETE FROM sessions WHERE id=?1", [id])? > 0;
        tx.commit()?;
        Ok(found)
    }

    /// A process that stopped mid-run leaves rows in RUNNING; nothing will finish them.
    pub fn recover(&self) -> Result<usize> {
        self.exec(
            "UPDATE runs SET status='ERROR', data=json_set(data,'$.status','ERROR','$.content','Interrupted: Chronos stopped while this run was in progress.') WHERE status IN ('RUNNING','PENDING')",
            &[],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn documents_filter_sort_and_page() {
        let db = Db::memory();
        for (i, g) in ["a", "b", "a"].iter().enumerate() {
            db.put("task", &i.to_string(), &json!({"id": i, "goal": g, "n": 10 - i})).unwrap();
        }
        let (rows, total) = db
            .list("task", Query { filters: vec![("goal", json!("a"))], sort: Some("n"), ascending: true, limit: 1, ..Default::default() })
            .unwrap();
        assert_eq!(total, 2);
        assert_eq!(rows[0]["id"], 2);
        let (missing, _) = db.list("task", Query { filters: vec![("gone", Value::Null)], ..Default::default() }).unwrap();
        assert_eq!(missing.len(), 3);
    }

    #[test]
    fn a_run_is_claimed_once() {
        let db = Db::memory();
        db.save_run(&json!({"run_id":"r","session_id":"s","status":"PAUSED","created_at":1}), "agent", "a").unwrap();
        assert!(db.claim_run("r", "PAUSED", "RUNNING").unwrap());
        assert!(!db.claim_run("r", "PAUSED", "RUNNING").unwrap());
        assert_eq!(db.run("r").unwrap().unwrap()["status"], "RUNNING");
    }

    #[test]
    fn deleting_a_session_leaves_nothing_of_it() {
        let db = Db::memory();
        for s in ["gone", "kept"] {
            db.ensure_session(s, "agent", "a", None, "n").unwrap();
            db.save_run(&json!({"run_id": s, "session_id": s, "status": "COMPLETED", "created_at": 1}), "agent", "a").unwrap();
            db.put("approval", s, &json!({"id": s, "session_id": s})).unwrap();
            db.exec("INSERT INTO spans(id,trace_id,name,type,start,status,session_id) VALUES(?1,?1,'n','AGENT',1,'OK',?1)", &[json!(s)]).unwrap();
        }
        assert!(db.delete_session("gone").unwrap());
        assert!(!db.delete_session("gone").unwrap());
        for table in ["runs", "spans", "sessions", "docs"] {
            assert_eq!(db.count(&format!("SELECT count(*) FROM {table}"), &[]).unwrap(), 1, "{table}");
        }
    }

    #[test]
    fn a_failed_update_changes_nothing() {
        let db = Db::memory();
        db.put("x", "1", &json!({"v": 1})).unwrap();
        let r: std::result::Result<_, rusqlite::Error> = db.update("x", "1", |d| {
            d["v"] = json!(2);
            Err(rusqlite::Error::InvalidQuery)
        });
        assert!(r.is_err());
        assert_eq!(db.get("x", "1").unwrap().unwrap()["v"], 1);
    }
}
