//! An offline stand-in used when no provider is configured. It is a small set of rules, not a
//! language model: it exercises tools, teams and approvals so the dashboard can be tried without a key.
use super::{Delta, Reply, Request, Sink, ToolCall, Usage};
use serde_json::{Value, json};
use std::time::Duration;

pub const PROVIDER: &str = "Demo";
pub const MODEL: &str = "chronos-demo";

fn numbers(text: &str) -> Vec<f64> {
    text.split(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-'))
        .filter_map(|w| w.trim_end_matches('.').parse().ok())
        .collect()
}

fn pick(text: &str, tools: &[&str], tool_defs: &Request<'_>) -> Option<(String, Value)> {
    let low = text.to_lowercase();
    let has = |t: &str| tools.contains(&t);
    let n = numbers(text);
    if n.len() >= 2 {
        for (tool, words) in [
            ("multiply", &["multiply", "times", "*", " x "][..]),
            ("divide", &["divide", "/"][..]),
            ("subtract", &["subtract", "minus", " - "][..]),
            ("add", &["add", "plus", "sum", "+"][..]),
        ] {
            if has(tool) && words.iter().any(|w| low.contains(w)) {
                return Some((tool.into(), json!({"a": n[0], "b": n[1]})));
            }
        }
    }
    if has("get_current_time") && ["time", "date", "today"].iter().any(|w| low.contains(w)) {
        return Some(("get_current_time".into(), json!({"timezone": "UTC"})));
    }
    if has("add_memory") && low.contains("remember") {
        let fact = text.split_once("emember").map(|x| x.1).unwrap_or(text).trim_start_matches(" that").trim();
        return Some(("add_memory".into(), json!({"memory": fact, "topics": ["demo"]})));
    }
    if has("save_file") && ["write", "save", "create"].iter().any(|w| low.contains(w)) && low.contains("file") {
        return Some(("save_file".into(), json!({"path": "demo-note.txt", "contents": text})));
    }
    if has("list_files") && low.contains("files") {
        return Some(("list_files".into(), json!({})));
    }
    if has("search_knowledge_base") && text.contains('?') {
        return Some(("search_knowledge_base".into(), json!({"query": text})));
    }
    if has("delegate_task_to_member") {
        let t = tool_defs.tools.iter().find(|t| t.name == "delegate_task_to_member")?;
        let id = t.parameters["properties"]["member_id"]["enum"][0].as_str()?;
        return Some(("delegate_task_to_member".into(), json!({"member_id": id, "task": text})));
    }
    None
}

pub async fn invoke(req: Request<'_>, sink: Sink<'_>) -> Result<Reply, String> {
    let last = req.messages.last().cloned().unwrap_or_default();
    let text = last["content"].as_str().unwrap_or("");
    let names: Vec<&str> = req.tools.iter().map(|t| t.name.as_str()).collect();
    let mut reply = Reply { provider_data: json!({"id": "demo"}), ..Default::default() };
    if last["role"] == "user"
        && let Some((name, args)) = pick(text, &names, &req)
    {
        reply.calls.push(ToolCall { id: format!("call_{}", crate::util::new_id()), name, args: Ok(args) });
    } else {
        let answer = if last["role"] == "tool" {
            format!("[Demo model] The {} tool returned: {text}", last["tool_name"].as_str().unwrap_or("last"))
        } else {
            format!(
                "[Demo model] You said: \"{}\". This is Chronos' offline stand-in, not a language model. \
                 Set ANTHROPIC_API_KEY or another provider key in .env and restart to get real answers.",
                crate::util::clip(text, 300)
            )
        };
        for word in answer.split_inclusive(' ') {
            sink(Delta::Text(word));
            tokio::time::sleep(Duration::from_millis(8)).await;
        }
        reply.text = answer;
    }
    let words = |s: &str| s.split_whitespace().count() as i64;
    reply.usage = Usage {
        input: req.messages.iter().map(|m| words(m["content"].as_str().unwrap_or(""))).sum(),
        output: words(&reply.text).max(1),
        ..Default::default()
    };
    Ok(reply)
}
