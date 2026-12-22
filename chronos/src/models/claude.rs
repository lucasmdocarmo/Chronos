//! Claude, through the official `anthropic` SDK. The SDK also reads `ANTHROPIC_AUTH_TOKEN`,
//! `ANTHROPIC_BASE_URL` and the sign-in stored by `ant auth login`.
use super::{Delta, Reply, Request, Sink, ToolCall, Usage};
use anthropic::{
    Client,
    types::beta::messages::{BetaContentBlockDelta, BetaMessageStreamEvent, MessageCreateParams},
};
use serde_json::{Value, json};
use std::sync::OnceLock;

pub const DEFAULT_MODEL: &str = "claude-opus-5-6";
const FALLBACK_BETA: &str = "server-side-fallback-2026-07-01";

fn client() -> Result<Client, String> {
    static CLIENT: OnceLock<Result<Client, String>> = OnceLock::new();
    CLIENT.get_or_init(|| Client::from_env().map_err(|e| e.to_string())).clone()
}

pub fn configured() -> bool {
    let set = |k: &str| std::env::var(k).is_ok_and(|v| !v.trim().is_empty());
    let signed_in = || {
        let dir = std::env::var_os("ANTHROPIC_CONFIG_DIR").map(std::path::PathBuf::from).or_else(|| {
            let home = std::env::var_os(if cfg!(windows) { "APPDATA" } else { "HOME" })?;
            Some(if cfg!(windows) { home.into() } else { std::path::Path::new(&home).join(".config") }.join("Anthropic"))
        });
        dir.is_some_and(|d| {
            let lower = d.with_file_name("anthropic");
            [d, lower].iter().any(|d| std::fs::read_dir(d.join("credentials")).is_ok_and(|mut f| f.next().is_some()))
        })
    };
    set("ANTHROPIC_API_KEY") || set("ANTHROPIC_AUTH_TOKEN") || set("ANTHROPIC_PROFILE") || signed_in()
}

/// Models that take adaptive thinking and `effort`. Older ones reject both.
fn adaptive(model: &str) -> bool {
    !["claude-3", "-4-5", "-4-1", "-4-0", "claude-opus-4-2", "claude-sonnet-4-2"].iter().any(|old| model.contains(old))
}

/// Models whose safety classifiers can decline a request, which Anthropic can retry on another model.
fn has_fallback(model: &str) -> bool {
    [
        "claude-fable-5-2", "claude-fable-5-1", "claude-opus-5-6", "claude-opus-5-5", "claude-opus-5",
        "claude-sonnet-5-6", "claude-sonnet-5-5",
    ]
    .contains(&model)
}

/// Converts neutral messages to Claude's: tool results of one turn share a single user message, and an
/// assistant turn of this run is sent back exactly as it was received, thinking blocks included.
fn convert(messages: &[Value]) -> (String, Vec<Value>) {
    let mut system = Vec::new();
    let mut out: Vec<Value> = Vec::new();
    let mut push = |role: &str, mut blocks: Vec<Value>| {
        if blocks.is_empty() {
            return;
        }
        match out.last_mut() {
            Some(last) if last["role"] == role && role == "user" => {
                last["content"].as_array_mut().expect("array").append(&mut blocks);
            }
            _ => out.push(json!({"role": role, "content": blocks})),
        }
    };
    for m in messages {
        let text = m["content"].as_str().unwrap_or("");
        match m["role"].as_str().unwrap_or("") {
            "system" => system.push(text),
            "tool" => push("user", vec![json!({
                "type": "tool_result", "tool_use_id": m["tool_call_id"], "content": text,
                "is_error": m["tool_call_error"].as_bool().unwrap_or(false),
            })]),
            "assistant" => {
                if let Some(raw) = m["provider_data"]["content"].as_array() {
                    push("assistant", raw.clone());
                    continue;
                }
                let mut blocks = Vec::new();
                if !text.is_empty() {
                    blocks.push(json!({"type": "text", "text": text}));
                }
                for c in m["tool_calls"].as_array().into_iter().flatten() {
                    let args: Value = serde_json::from_str(c["function"]["arguments"].as_str().unwrap_or("{}"))
                        .unwrap_or_else(|_| json!({}));
                    blocks.push(json!({"type": "tool_use", "id": c["id"], "name": c["function"]["name"], "input": args}));
                }
                push("assistant", blocks);
            }
            _ if !text.is_empty() => push("user", vec![json!({"type": "text", "text": text})]),
            _ => {}
        }
    }
    (system.join("\n\n"), out)
}

/// After a fallback, blocks before the boundary that belong to the model that declined must not be
/// replayed or run. Empty text blocks are rejected in requests.
fn replayable(content: Vec<Value>) -> Vec<Value> {
    let boundary = content.iter().rposition(|b| b["type"] == "fallback");
    content
        .into_iter()
        .enumerate()
        .filter(|(i, b)| {
            let kind = b["type"].as_str().unwrap_or("");
            let before = boundary.is_some_and(|b| *i < b);
            !(before && kind != "text" && kind != "fallback") && !(kind == "text" && b["text"] == "")
        })
        .map(|(_, b)| b)
        .collect()
}

pub async fn invoke(req: Request<'_>, sink: Sink<'_>) -> Result<Reply, String> {
    let client = client().map_err(|e| format!("Anthropic is not configured: {e}"))?;
    let model = req.model.id.as_str();
    let (system, messages) = convert(req.messages);
    let mut body = json!({
        "model": model,
        "max_tokens": req.model.max_tokens.unwrap_or(64_000),
        "messages": messages,
        "cache_control": {"type": "ephemeral"},
    });
    if !system.is_empty() {
        body["system"] = json!(system);
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters,
                            "eager_input_streaming": true}))
            .collect();
    }
    if adaptive(model) {
        body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        body["output_config"] = json!({"effort": req.model.effort.as_deref().unwrap_or("medium")});
    }
    if has_fallback(model) {
        body["fallbacks"] = json!("default");
    }
    let mut params: MessageCreateParams =
        serde_json::from_value(body).map_err(|e| format!("Could not build the Claude request: {e}"))?;
    if has_fallback(model) {
        params = params.add_beta(FALLBACK_BETA);
    }

    let mut stream = client
        .beta()
        .messages()
        .create_stream(params)
        .accumulate()
        .await
        .map_err(|e| format!("Claude request failed: {e}"))?;
    while let Some(event) = stream.try_next().await.map_err(|e| format!("Claude stream failed: {e}"))? {
        if let Some(text) = event.text_delta() {
            sink(Delta::Text(text));
        } else if let BetaMessageStreamEvent::ContentBlockDelta(e) = &event
            && let BetaContentBlockDelta::Thinking(d) = &e.delta
            && !d.thinking.is_empty()
        {
            sink(Delta::Reasoning(&d.thinking));
        }
    }
    let message = stream.final_message().await.map_err(|e| format!("Claude stream failed: {e}"))?;
    read(serde_json::to_value(&message).map_err(|e| e.to_string())?)
}

fn read(message: Value) -> Result<Reply, String> {
    let stop = message["stop_reason"].as_str().unwrap_or("");
    match stop {
        "refusal" => {
            let why = message["stop_details"]["explanation"].as_str().unwrap_or("no explanation given");
            return Err(format!("Claude declined this request: {why}"));
        }
        "schema_enforcement_failed" => return Err("Claude could not produce a valid tool call. Try again.".into()),
        "model_context_window_exceeded" => return Err("The conversation no longer fits the model's context window.".into()),
        _ => {}
    }
    let n = |k: &str| message["usage"][k].as_i64().unwrap_or(0);
    let mut reply = Reply {
        usage: Usage {
            input: n("input_tokens") + n("cache_read_input_tokens") + n("cache_creation_input_tokens"),
            output: n("output_tokens"),
            reasoning: 0,
            cache_read: n("cache_read_input_tokens"),
            cache_write: n("cache_creation_input_tokens"),
        },
        model: message["model"].as_str().map(str::to_owned),
        ..Default::default()
    };
    let content = replayable(message["content"].as_array().cloned().unwrap_or_default());
    for b in &content {
        match b["type"].as_str().unwrap_or("") {
            "text" => reply.text.push_str(b["text"].as_str().unwrap_or("")),
            "thinking" => reply.reasoning.push_str(b["thinking"].as_str().unwrap_or("")),
            "tool_use" => {
                if stop != "tool_use" {
                    return Err("The model reached its output limit in the middle of a tool call. Raise max_tokens.".into());
                }
                reply.calls.push(ToolCall {
                    id: b["id"].as_str().unwrap_or("").into(),
                    name: b["name"].as_str().unwrap_or("").into(),
                    args: if b["input"].is_object() { Ok(b["input"].clone()) } else { Err("Arguments are not valid JSON".into()) },
                });
            }
            _ => {}
        }
    }
    reply.provider_data = json!({"id": message["id"], "content": content});
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tool_results_of_one_turn_share_a_message() {
        let (system, out) = convert(&[
            json!({"role":"system","content":"S"}),
            json!({"role":"user","content":"hi"}),
            json!({"role":"assistant","content":"","tool_calls":[{"id":"1","function":{"name":"f","arguments":"{}"}},{"id":"2","function":{"name":"f","arguments":"{}"}}]}),
            json!({"role":"tool","tool_call_id":"1","content":"a"}),
            json!({"role":"tool","tool_call_id":"2","content":"b","tool_call_error":true}),
        ]);
        assert_eq!(system, "S");
        assert_eq!(out.len(), 3);
        assert_eq!(out[2]["content"].as_array().unwrap().len(), 2);
        assert_eq!(out[2]["content"][1]["is_error"], true);
    }

    #[test]
    fn calls_before_a_fallback_are_dropped() {
        let kept = replayable(vec![
            json!({"type":"thinking","thinking":"x"}),
            json!({"type":"tool_use","id":"old"}),
            json!({"type":"text","text":"partial"}),
            json!({"type":"fallback"}),
            json!({"type":"tool_use","id":"new"}),
        ]);
        let kinds: Vec<_> = kept.iter().map(|b| b["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["text", "fallback", "tool_use"]);
    }

    #[test]
    fn a_cut_off_call_is_not_run() {
        let m = json!({"stop_reason":"max_tokens","content":[{"type":"tool_use","id":"1","name":"f","input":{}}]});
        assert!(read(m).is_err());
    }

    #[test]
    fn older_models_get_no_adaptive_thinking() {
        assert!(adaptive("claude-opus-5-6") && adaptive("claude-haiku-5-5") && adaptive("claude-sonnet-4-6"));
        assert!(!adaptive("claude-haiku-4-5") && !adaptive("claude-opus-4-20250514"));
    }
}
