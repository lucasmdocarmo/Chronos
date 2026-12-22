//! One error type for the API: a status code and the `{"detail": ...}` body that clients expect.
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};

#[derive(Debug)]
pub struct ApiError(pub StatusCode, pub Value);

pub type ApiResult<T = Json<Value>> = Result<T, ApiError>;

impl ApiError {
    pub fn new(code: u16, detail: impl Into<String>) -> Self {
        let status = StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        Self(status, Value::String(detail.into()))
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(404, format!("{what} not found"))
    }
    pub fn bad(detail: impl Into<String>) -> Self {
        Self::new(400, detail)
    }
    pub fn invalid(detail: impl Into<String>) -> Self {
        Self::new(422, detail)
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(409, detail)
    }
    /// The field-level 422 body for a missing field.
    pub fn missing(field: &str, input: Value) -> Self {
        Self(
            StatusCode::UNPROCESSABLE_ENTITY,
            json!([{"type": "missing", "loc": ["body", field], "msg": "Field required", "input": input}]),
        )
    }
    pub fn text(&self) -> String {
        match &self.1 {
            Value::String(s) => s.clone(),
            other => other.to_string(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        if self.0.is_server_error() {
            tracing::error!(detail = %self.1, "request failed");
        }
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new(500, format!("Database error: {e}"))
    }
}
