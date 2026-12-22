//! The OpenAI chat-completions protocol, which many providers also serve.
use super::{Delta, Reply, Request, Sink, ToolCall, Usage};
use crate::util::clip;
use futures::StreamExt;
use serde_json::{Value, json};
use std::time::Duration;

fn wire_message(m: &Value) -> Value {
    let mut out = json!({"role": m["role"], "content": m["content"]});
    if let Some(calls) = m["tool_calls"].as_array().filter(|c| !c.is_empty()) {
        out["tool_calls"] = calls
            .iter()
            .map(|c| json!({"id": c["id"], "type": "function", "function": {
                "name": c["function"]["name"], "arguments": c["function"]["arguments"]}}))
            .collect();
        if m["content"].as_str().is_none_or(str::is_empty) {
            out["content"] = Value::Null;
        }
    }
    if m["role"] == "tool" {
        out["tool_call_id"] = m["tool_call_id"].clone();
    }
    out
}

pub async fn invoke(
    http: &reqwest::Client,
    provider: &str,
    base: &str,
    key: Option<&str>,
    req: Request<'_>,
    sink: Sink<'_>,
) -> Result<Reply, String> {
    let mut body = json!({
        "model": req.model.id,
        "messages": req.messages.iter().map(wire_message).collect::<Vec<_>>(),
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if let Some(n) = req.model.max_tokens {
        // OpenAI's current models take only the newer name; other servers may know only the older.
        body[if provider == "OpenAI" { "max_completion_tokens" } else { "max_tokens" }] = json!(n);
    }
    if !req.tools.is_empty() {
        body["tools"] = req
            .tools
            .iter()
            .map(|t| json!({"type": "function", "function": {
                "name": t.name, "description": t.description, "parameters": t.parameters}}))
            .collect();
    }

    let url = format!("{}/chat/completions", base.trim_end_matches('/'));
    let mut attempt = 0;
    let response = loop {
        let mut call = http.post(&url).json(&body);
        if let Some(key) = key {
            call = call.bearer_auth(key);
        }
        let retryable = match call.send().await {
            Ok(r) if r.status().is_success() => break r,
            Ok(r) => {
                let status = r.status();
                let text = r.text().await.unwrap_or_default();
                let detail = serde_json::from_str::<Value>(&text)
                    .ok()
                    .and_then(|v| v["error"]["message"].as_str().map(str::to_owned))
                    .unwrap_or(text);
                let message = format!("{provider} returned {status}: {}", clip(&detail, 500));
                if status.as_u16() != 429 && !status.is_server_error() {
                    return Err(message);
                }
                message
            }
            Err(e) => format!("Could not reach {provider}: {}", e.without_url()),
        };
        attempt += 1;
        if attempt > 2 {
            return Err(retryable);
        }
        tokio::time::sleep(Duration::from_millis(500 << attempt)).await;
    };

    let mut state = Accumulator::default();
    let mut lines = Lines::default();
    let mut stream = response.bytes_stream();
    'read: while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("{provider} stream failed: {}", e.without_url()))?;
        for line in lines.push(&chunk) {
            let Some(data) = line.strip_prefix("data:").map(str::trim) else { continue };
            if data == "[DONE]" {
                state.done = true;
                break 'read;
            }
            if let Ok(event) = serde_json::from_str::<Value>(data) {
                state.event(provider, &event, sink)?;
            }
        }
    }
    state.finish(provider)
}

/// Splits a byte stream into lines. A multi-byte character can straddle two chunks, so bytes are
/// decoded only once a whole line has arrived.
#[derive(Default)]
struct Lines(Vec<u8>);

impl Lines {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.0.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(i) = self.0.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.0.drain(..=i).collect();
            out.push(String::from_utf8_lossy(&line).trim_end().to_owned());
        }
        out
    }
}

#[derive(Default)]
struct Accumulator {
    reply: Reply,
    calls: Vec<(String, String, String)>,
    finish: Option<String>,
    done: bool,
}

impl Accumulator {
    fn event(&mut self, provider: &str, e: &Value, sink: Sink<'_>) -> Result<(), String> {
        if let Some(error) = e.get("error").filter(|x| !x.is_null()) {
            let text = error["message"].as_str().map(str::to_owned).unwrap_or_else(|| error.to_string());
            return Err(format!("{provider} failed while answering: {}", clip(&text, 500)));
        }
        if self.reply.provider_data.is_null() && e["id"].is_string() {
            self.reply.provider_data = json!({"id": e["id"]});
        }
        if let Some(u) = e.get("usage").filter(|u| u.is_object()) {
            let n = |v: &Value| v.as_i64().unwrap_or(0);
            self.reply.usage = Usage {
                input: n(&u["prompt_tokens"]),
                output: n(&u["completion_tokens"]),
                reasoning: n(&u["completion_tokens_details"]["reasoning_tokens"]),
                cache_read: n(&u["prompt_tokens_details"]["cached_tokens"]),
                cache_write: 0,
            };
        }
        let choice = &e["choices"][0];
        if let Some(f) = choice["finish_reason"].as_str() {
            self.finish = Some(f.to_owned());
        }
        let delta = &choice["delta"];
        if let Some(t) = delta["reasoning_content"].as_str().or(delta["reasoning"].as_str()).filter(|t| !t.is_empty()) {
            self.reply.reasoning.push_str(t);
            sink(Delta::Reasoning(t));
        }
        if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
            self.reply.text.push_str(t);
            sink(Delta::Text(t));
        }
        for c in delta["tool_calls"].as_array().into_iter().flatten() {
            let i = c["index"].as_u64().map(|i| i as usize).unwrap_or(self.calls.len());
            if i > 255 {
                return Err(format!("{provider} sent an invalid tool call index"));
            }
            while self.calls.len() <= i {
                self.calls.push(Default::default());
            }
            let slot = &mut self.calls[i];
            if let Some(id) = c["id"].as_str().filter(|s| !s.is_empty()) {
                slot.0 = id.to_owned();
            }
            if let Some(name) = c["function"]["name"].as_str().filter(|s| !s.is_empty()) {
                slot.1 = name.to_owned();
            }
            slot.2.push_str(c["function"]["arguments"].as_str().unwrap_or(""));
        }
        Ok(())
    }

    fn finish(mut self, provider: &str) -> Result<Reply, String> {
        match self.finish.as_deref() {
            // A call cut off by the token limit can be valid JSON and still be incomplete.
            Some("length") if !self.calls.is_empty() => {
                return Err("The model reached its output limit in the middle of a tool call. Raise max_tokens.".into());
            }
            Some("content_filter") => return Err(format!("{provider} withheld the answer (content filter).")),
            None if !self.done => return Err(format!("{provider} closed the stream before the answer was complete.")),
            _ => {}
        }
        for (id, name, args) in self.calls.into_iter().filter(|c| !c.1.is_empty()) {
            let text = if args.trim().is_empty() { "{}" } else { args.as_str() };
            self.reply.calls.push(ToolCall {
                id: if id.is_empty() { format!("call_{}", crate::util::new_id()) } else { id },
                name,
                args: serde_json::from_str(text).map_err(|e| format!("Arguments are not valid JSON: {e}")),
            });
        }
        Ok(self.reply)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_survive_split_characters() {
        let mut l = Lines::default();
        let bytes = "data: é\nnext".as_bytes();
        assert!(l.push(&bytes[..7]).is_empty());
        assert_eq!(l.push(&bytes[7..]), vec!["data: é"]);
    }

    #[test]
    fn tool_calls_are_joined_across_events() {
        let mut a = Accumulator::default();
        let mut sink = |_: Delta<'_>| {};
        for d in [
            json!({"index":0,"id":"c1","function":{"name":"add","arguments":"{\"a\":"}}),
            json!({"index":0,"function":{"arguments":"1}"}}),
        ] {
            a.event("X", &json!({"choices":[{"delta":{"tool_calls":[d]}}]}), &mut sink).unwrap();
        }
        a.event("X", &json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}), &mut sink).unwrap();
        let r = a.finish("X").unwrap();
        assert_eq!(r.calls[0].name, "add");
        assert_eq!(r.calls[0].args, Ok(json!({"a": 1})));
    }

    #[test]
    fn a_truncated_stream_is_an_error() {
        let mut a = Accumulator::default();
        a.event("X", &json!({"choices":[{"delta":{"content":"par"}}]}), &mut |_: Delta<'_>| {}).unwrap();
        assert!(a.finish("X").is_err());
    }
}
