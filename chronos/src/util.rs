//! Small helpers shared by every module.
use chrono::{DateTime, SecondsFormat, TimeZone, Utc};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub fn now() -> i64 {
    Utc::now().timestamp()
}

/// Seconds since the epoch, with sub-second precision.
pub fn now_f() -> f64 {
    Utc::now().timestamp_micros() as f64 / 1e6
}

pub fn new_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Epoch seconds as the ISO-8601 form that the API uses, such as `2026-01-31T09:00:00Z`.
pub fn iso(secs: i64) -> String {
    Utc.timestamp_opt(secs, 0)
        .single()
        .unwrap_or_else(|| DateTime::<Utc>::from(std::time::UNIX_EPOCH))
        .to_rfc3339_opts(SecondsFormat::Secs, true)
}

pub fn iso_f(secs: f64) -> String {
    Utc.timestamp_micros((secs * 1e6) as i64)
        .single()
        .unwrap_or_else(|| DateTime::<Utc>::from(std::time::UNIX_EPOCH))
        .to_rfc3339_opts(SecondsFormat::Micros, true)
}

/// Cuts text to at most `max` characters, marking that it was cut.
pub fn clip(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_owned(),
    }
}

/// `My Agent!` becomes `my-agent`.
pub fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_end_matches('-').to_owned();
    if out.is_empty() { new_id() } else { out }
}

/// The paginated envelope used by every list endpoint.
pub fn page(data: Vec<Value>, total: i64, page: i64, limit: i64) -> Value {
    let pages = if limit > 0 { (total + limit - 1) / limit } else { 0 };
    json!({"data": data, "meta": {
        "page": page, "limit": limit, "total_pages": pages, "total_count": total, "search_time_ms": 0.0
    }})
}

pub fn str_of<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

pub fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Removes keys whose value is null, one level deep.
pub fn drop_nulls(mut v: Value) -> Value {
    if let Some(map) = v.as_object_mut() {
        map.retain(|_, x| !x.is_null());
    }
    v
}

/// A full path without the `\\?\` that Windows puts in front of it. People do not expect to see it, and
/// `cmd` cannot start in a folder that is written this way.
pub fn plain_path(path: &Path) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC") => rest.into(),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths_are_shown_as_people_write_them() {
        for (given, plain) in [(r"\\?\C:\Users\me", r"C:\Users\me"), (r"\\?\UNC\server\x", r"\\?\UNC\server\x"), ("/home/me", "/home/me")] {
            assert_eq!(plain_path(Path::new(given)), Path::new(plain));
        }
    }
}
