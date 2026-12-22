//! The HTTP API, the checks on every request and the built-in dashboard files.
mod components;
pub use components::save_new;
mod data;
mod runs;

use crate::{engine::Engine, error::ApiError, util};
use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, FromRequest, Multipart, Request, State},
    http::{HeaderMap, Method, StatusCode, Uri, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use include_dir::{Dir, include_dir};
use serde_json::{Map, Value, json};
use std::{collections::HashMap, sync::Arc};

static UI: Dir<'_> = include_dir!("$CARGO_MANIFEST_DIR/ui");

pub struct App {
    pub engine: Arc<Engine>,
    pub started: i64,
    pub data: std::path::PathBuf,
    pub key: Option<String>,
    /// Listening on this computer only, so requests must be addressed to it.
    pub local_only: bool,
}

pub type AppState = State<Arc<App>>;
pub type Params = axum::extract::Query<HashMap<String, String>>;

pub fn router(app: Arc<App>) -> Router {
    Router::new()
        .merge(components::routes())
        .merge(runs::routes())
        .merge(data::routes())
        .fallback(asset)
        .layer(middleware::from_fn_with_state(app.clone(), guard))
        .layer(DefaultBodyLimit::max(20 * 1024 * 1024))
        .with_state(app)
}

fn host_name(authority: &str) -> &str {
    match authority.strip_prefix('[') {
        Some(rest) => rest.split(']').next().unwrap_or(""),
        None => authority.split(':').next().unwrap_or(""),
    }
}

/// Protects a local server that needs no sign-in. Any website can send requests to localhost, so a
/// request that a browser marks as coming from another site is refused, and so is one addressed to a
/// name that merely resolves here. When a key is set, the API also requires it.
async fn guard(State(app): AppState, request: Request, next: Next) -> Response {
    let headers = request.headers();
    let text = |name: header::HeaderName| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("");
    let host = text(header::HOST);
    if app.local_only && !matches!(host_name(host), "localhost" | "127.0.0.1" | "::1") {
        return ApiError::new(403, "Chronos answers only at localhost").into_response();
    }
    let origin = text(header::ORIGIN);
    if !origin.is_empty() && origin.split_once("://").map(|x| x.1) != Some(host) {
        return ApiError::new(403, "Requests from other sites are not allowed").into_response();
    }
    if headers.get("sec-fetch-site").is_some_and(|v| v == "cross-site") && request.method() != Method::GET {
        return ApiError::new(403, "Requests from other sites are not allowed").into_response();
    }
    let open = request.uri().path() == "/health" || is_asset(request.uri());
    if let Some(key) = app.key.as_deref().filter(|_| !open) {
        let given = text(header::AUTHORIZATION).strip_prefix("Bearer ").unwrap_or("");
        if !same(given.as_bytes(), key.as_bytes()) {
            return ApiError::new(401, "Invalid or missing key").into_response();
        }
    }
    let mut response = next.run(request).await;
    let h = response.headers_mut();
    h.insert(header::X_CONTENT_TYPE_OPTIONS, "nosniff".parse().expect("header"));
    h.insert(header::X_FRAME_OPTIONS, "DENY".parse().expect("header"));
    h.insert(
        header::CONTENT_SECURITY_POLICY,
        "default-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; frame-ancestors 'none'; base-uri 'none'".parse().expect("header"),
    );
    response
}

/// Compares without stopping at the first difference, so timing says nothing about the key.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}

fn asset_path(uri: &Uri) -> &str {
    match uri.path().trim_start_matches('/') {
        "" => "index.html",
        p => p,
    }
}

fn is_asset(uri: &Uri) -> bool {
    UI.get_file(asset_path(uri)).is_some()
}

async fn asset(uri: Uri) -> Response {
    let path = asset_path(&uri);
    let Some(file) = UI.get_file(path) else {
        return ApiError::new(404, "Not Found").into_response();
    };
    let kind = match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "svg" => "image/svg+xml",
        _ => "application/octet-stream",
    };
    (StatusCode::OK, [(header::CONTENT_TYPE, kind), (header::CACHE_CONTROL, "no-cache")], file.contents()).into_response()
}

// ---- request helpers ------------------------------------------------------------------------

/// A JSON body. A malformed one is answered with a 422.
pub struct Body(pub Value);

impl<S: Send + Sync> FromRequest<S> for Body {
    type Rejection = ApiError;
    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let bytes = Bytes::from_request(request, state).await.map_err(|e| ApiError::new(413, e.to_string()))?;
        if bytes.is_empty() {
            return Ok(Self(json!({})));
        }
        let v: Value = serde_json::from_slice(&bytes).map_err(|e| ApiError::invalid(format!("The body is not valid JSON: {e}")))?;
        if !v.is_object() {
            return Err(ApiError::invalid("The body must be a JSON object"));
        }
        Ok(Self(v))
    }
}

pub struct Upload {
    pub name: String,
    pub kind: String,
    pub bytes: Vec<u8>,
}

/// Form fields from a multipart, URL-encoded or JSON body.
pub struct Form {
    pub fields: Map<String, Value>,
    pub file: Option<Upload>,
}

impl Form {
    pub fn text(&self, name: &str) -> Option<String> {
        match self.fields.get(name)? {
            Value::String(s) if s.is_empty() => None,
            Value::String(s) => Some(s.clone()),
            Value::Null => None,
            other => Some(other.to_string()),
        }
    }
    pub fn flag(&self, name: &str, default: bool) -> bool {
        self.text(name).map_or(default, |s| matches!(s.to_lowercase().as_str(), "true" | "1" | "yes" | "on"))
    }
}

impl<S: Send + Sync> FromRequest<S> for Form {
    type Rejection = ApiError;
    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let kind = content_type(request.headers());
        let mut out = Self { fields: Map::new(), file: None };
        if kind.starts_with("multipart/form-data") {
            let bad = |e: axum::extract::multipart::MultipartError| ApiError::new(e.status().as_u16(), e.body_text());
            let mut parts = Multipart::from_request(request, state).await.map_err(|e| ApiError::bad(e.body_text()))?;
            while let Some(part) = parts.next_field().await.map_err(bad)? {
                let name = part.name().unwrap_or("").to_owned();
                if let Some(file) = part.file_name().map(str::to_owned) {
                    let kind = part.content_type().unwrap_or("").to_owned();
                    let bytes = part.bytes().await.map_err(bad)?.to_vec();
                    out.file = Some(Upload { name: file, kind, bytes });
                } else {
                    out.fields.insert(name, Value::String(part.text().await.map_err(bad)?));
                }
            }
        } else if kind.starts_with("application/x-www-form-urlencoded") {
            let axum::extract::Form(map) = axum::extract::Form::<HashMap<String, String>>::from_request(request, state).await.map_err(|e| ApiError::invalid(e.body_text()))?;
            out.fields = map.into_iter().map(|(k, v)| (k, Value::String(v))).collect();
        } else {
            let Body(v) = Body::from_request(request, state).await?;
            out.fields = v.as_object().cloned().unwrap_or_default();
        }
        Ok(out)
    }
}

fn content_type(h: &HeaderMap) -> String {
    h.get(header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).unwrap_or("").to_lowercase()
}

/// `page` and `limit` from the query string, within bounds.
pub fn paging(q: &HashMap<String, String>, default: i64) -> Result<(i64, i64), ApiError> {
    let read = |name: &str, default: i64, max: i64| match q.get(name).filter(|s| !s.is_empty()) {
        None => Ok(default),
        Some(s) => s.parse().ok().filter(|n| (1..=max).contains(n)).ok_or_else(|| ApiError::invalid(format!("{name} must be from 1 to {max}"))),
    };
    Ok((read("page", 1, 1_000_000)?, read("limit", default, 1000)?))
}

pub fn wanted<'a>(q: &'a HashMap<String, String>, name: &str) -> Option<&'a str> {
    q.get(name).map(String::as_str).filter(|s| !s.is_empty())
}

pub fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

pub fn info(app: &App) -> Value {
    json!({"os_id": "chronos", "name": "Chronos", "version": env!("CARGO_PKG_VERSION"), "instantiated_at": util::iso(app.started)})
}
