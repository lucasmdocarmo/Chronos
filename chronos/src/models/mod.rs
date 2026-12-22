//! Model providers behind one interface. Messages use a provider-neutral JSON shape:
//! `{role, content, tool_calls?, tool_call_id?, tool_name?, provider_data?}`.
pub mod claude;
pub mod demo;
pub mod openai;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModelRef {
    pub provider: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<i64>,
    /// Claude only: low, medium, high, xhigh or max.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
}

#[derive(Clone, Debug)]
pub struct ToolDef {
    pub name: String,
    pub description: String,
    pub parameters: Value,
    pub requires_confirmation: bool,
}

pub struct Request<'a> {
    pub model: &'a ModelRef,
    pub messages: &'a [Value],
    pub tools: &'a [ToolDef],
}

#[derive(Clone, Debug)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// The arguments, or why they could not be read.
    pub args: Result<Value, String>,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Debug, Default)]
pub struct Reply {
    pub text: String,
    pub reasoning: String,
    pub calls: Vec<ToolCall>,
    pub usage: Usage,
    /// Whatever the provider needs back on the next request of the same run.
    pub provider_data: Value,
    /// The model that answered, when the provider reports it.
    pub model: Option<String>,
}

pub enum Delta<'a> {
    Text(&'a str),
    Reasoning(&'a str),
}

pub type Sink<'a> = &'a mut (dyn FnMut(Delta<'_>) + Send);

/// A provider that speaks the OpenAI chat-completions protocol.
struct Compat {
    name: &'static str,
    key: &'static str,
    url: &'static str,
    default_model: &'static str,
}

const COMPAT: &[Compat] = &[
    Compat { name: "OpenAI", key: "OPENAI_API_KEY", url: "https://api.openai.com/v1", default_model: "gpt-5.6-luna" },
    Compat { name: "OpenRouter", key: "OPENROUTER_API_KEY", url: "https://openrouter.ai/api/v1", default_model: "" },
    Compat { name: "Groq", key: "GROQ_API_KEY", url: "https://api.groq.com/openai/v1", default_model: "" },
    Compat { name: "Google", key: "GEMINI_API_KEY", url: "https://generativelanguage.googleapis.com/v1beta/openai", default_model: "" },
    Compat { name: "Mistral", key: "MISTRAL_API_KEY", url: "https://api.mistral.ai/v1", default_model: "" },
    Compat { name: "DeepSeek", key: "DEEPSEEK_API_KEY", url: "https://api.deepseek.com/v1", default_model: "" },
    Compat { name: "xAI", key: "XAI_API_KEY", url: "https://api.x.ai/v1", default_model: "" },
    Compat { name: "Ollama", key: "OLLAMA_HOST", url: "http://127.0.0.1:11434/v1", default_model: "" },
    Compat { name: "Custom", key: "CHRONOS_CUSTOM_BASE_URL", url: "", default_model: "" },
];

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty())
}

/// The environment variables that hold keys.
pub fn key_names() -> impl Iterator<Item = &'static str> {
    let own = ["CHRONOS_KEY", "CHRONOS_CUSTOM_API_KEY", "ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN"];
    own.into_iter().chain(COMPAT.iter().map(|c| c.key).filter(|k| k.ends_with("_API_KEY")))
}

fn compat(provider: &str) -> Option<&'static Compat> {
    COMPAT.iter().find(|c| c.name.eq_ignore_ascii_case(provider))
}

fn is_claude(provider: &str) -> bool {
    provider.eq_ignore_ascii_case("anthropic")
}

/// Base URL and key for an OpenAI-compatible provider, from the environment.
fn endpoint(c: &Compat) -> Option<(String, Option<String>)> {
    match c.name {
        "Ollama" => {
            let host = env("OLLAMA_HOST")?;
            let host = if host.contains("://") { host } else { format!("http://{host}") };
            Some((format!("{}/v1", host.trim_end_matches('/').trim_end_matches("/v1")), None))
        }
        "Custom" => Some((env("CHRONOS_CUSTOM_BASE_URL")?, env("CHRONOS_CUSTOM_API_KEY"))),
        "OpenAI" => Some((env("OPENAI_BASE_URL").unwrap_or_else(|| c.url.into()), Some(env(c.key)?))),
        _ => Some((c.url.into(), Some(env(c.key)?))),
    }
}

/// What the dashboard shows about each provider. Keys themselves are never returned.
pub fn providers() -> Vec<Value> {
    let mut out = vec![json!({
        "name": "Anthropic", "configured": claude::configured(), "env": "ANTHROPIC_API_KEY",
        "default_model": claude::DEFAULT_MODEL,
        "models": ["claude-opus-5-6", "claude-sonnet-5-6", "claude-haiku-5-5", "claude-fable-5-2"],
    })];
    for c in COMPAT {
        let models: Vec<&str> = [c.default_model].into_iter().filter(|m| !m.is_empty()).collect();
        out.push(json!({
            "name": c.name, "configured": endpoint(c).is_some(), "env": c.key,
            "default_model": (!c.default_model.is_empty()).then_some(c.default_model), "models": models,
        }));
    }
    out.push(json!({"name": demo::PROVIDER, "configured": true, "env": null, "default_model": demo::MODEL, "models": [demo::MODEL]}));
    out
}

/// The model used by components that do not name one: `CHRONOS_MODEL` (`provider:id`), then the first
/// provider with credentials and a known default, then the offline demo model.
pub fn default_model() -> ModelRef {
    let of = |provider: &str, id: &str| ModelRef { provider: provider.into(), id: id.into(), ..Default::default() };
    if let Some((provider, id)) = env("CHRONOS_MODEL").as_deref().and_then(|s| s.split_once(':')) {
        return of(provider, id);
    }
    if claude::configured() {
        return of("Anthropic", claude::DEFAULT_MODEL);
    }
    COMPAT
        .iter()
        .find(|c| !c.default_model.is_empty() && endpoint(c).is_some())
        .map(|c| of(c.name, c.default_model))
        .unwrap_or_else(|| of(demo::PROVIDER, demo::MODEL))
}

pub fn known(provider: &str) -> bool {
    is_claude(provider) || provider == demo::PROVIDER || compat(provider).is_some()
}

pub struct Models {
    http: reqwest::Client,
}

impl Models {
    pub fn new() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(15))
            .read_timeout(std::time::Duration::from_secs(300))
            .build()
            .expect("HTTP client");
        Self { http }
    }

    /// Sends one request and streams it into `sink`. The error is a message fit to show the user.
    pub async fn invoke(&self, req: Request<'_>, sink: Sink<'_>) -> Result<Reply, String> {
        let provider = req.model.provider.as_str();
        if provider == demo::PROVIDER {
            return demo::invoke(req, sink).await;
        }
        if is_claude(provider) {
            return claude::invoke(req, sink).await;
        }
        let Some(c) = compat(provider) else {
            return Err(format!("Unknown model provider: {provider}"));
        };
        let Some((url, key)) = endpoint(c) else {
            return Err(format!("{} is not configured. Set {} and restart Chronos.", c.name, c.key));
        };
        openai::invoke(&self.http, c.name, &url, key.as_deref(), req, sink).await
    }
}

/// Checks tool arguments against the parts of JSON Schema that Chronos tools use: required
/// properties and primitive types. Models can return arguments that ignore the schema.
pub fn check_args(schema: &Value, args: &Value) -> Result<(), String> {
    let Some(map) = args.as_object() else {
        return Err("Tool arguments must be a JSON object".into());
    };
    for name in schema["required"].as_array().into_iter().flatten().filter_map(Value::as_str) {
        if map.get(name).is_none_or(Value::is_null) {
            return Err(format!("Missing required argument: {name}"));
        }
    }
    for (name, value) in map {
        let Some(want) = schema["properties"][name]["type"].as_str() else { continue };
        let ok = value.is_null()
            || match want {
                "string" => value.is_string(),
                "number" => value.is_number(),
                "integer" => value.as_f64().is_some_and(|f| f.fract() == 0.0),
                "boolean" => value.is_boolean(),
                "array" => value.is_array(),
                "object" => value.is_object(),
                _ => true,
            };
        if !ok {
            return Err(format!("Argument {name} must be of type {want}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arguments_are_checked_against_the_schema() {
        let schema = json!({"type":"object","properties":{"a":{"type":"number"},"n":{"type":"integer"}},"required":["a"]});
        assert!(check_args(&schema, &json!({"a": 1.5})).is_ok());
        assert!(check_args(&schema, &json!({"a": 1, "n": 2.0})).is_ok());
        assert!(check_args(&schema, &json!({})).unwrap_err().contains("a"));
        assert!(check_args(&schema, &json!({"a": "1"})).is_err());
        assert!(check_args(&schema, &json!({"a": 1, "n": 2.5})).is_err());
        assert!(check_args(&schema, &json!([1])).is_err());
    }
}
