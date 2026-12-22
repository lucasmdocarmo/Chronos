//! The built-in tools. A toolkit is a named group that an agent enables; each function in it is what
//! the model sees. To add a tool, add its definition to `toolkit` and its code to `run`.
use crate::{
    db::Db,
    goals, knowledge,
    models::{self, ToolDef},
    util,
};
use serde_json::{Value, json};
use std::{
    net::IpAddr,
    path::{Component, Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::io::{AsyncRead, AsyncReadExt};

pub struct ToolContext<'a> {
    pub db: &'a Db,
    pub workspace: &'a Path,
    pub user_id: &'a str,
}

pub const TOOLKITS: &[(&str, &str)] = &[
    ("calculator", "Arithmetic: add, subtract, multiply, divide, powers, roots, factorials and primes."),
    ("clock", "The current date and time in any time zone."),
    ("web_reader", "Read the text of a public web page by its address."),
    ("files", "List, read, write and delete files in the Chronos workspace folder. Writing and deleting ask first."),
    ("shell", "Run shell commands in the workspace folder, as you. Every command asks first."),
    ("goals", "See the goals on the board and propose tasks for them. A person decides which proposals to accept."),
];

fn def(name: &str, description: &str, properties: Value, required: &[&str], confirm: bool) -> ToolDef {
    ToolDef {
        name: name.into(),
        description: description.into(),
        parameters: json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false}),
        requires_confirmation: confirm,
    }
}

pub fn toolkit(name: &str) -> Vec<ToolDef> {
    let ab = || json!({"a": {"type": "number", "description": "First number"}, "b": {"type": "number", "description": "Second number"}});
    let n = |kind: &str| json!({"n": {"type": kind, "description": "The number"}});
    let path = || json!({"type": "string", "description": "Path relative to the workspace folder"});
    match name {
        "calculator" => vec![
            def("add", "Add two numbers and return the result.", ab(), &["a", "b"], false),
            def("subtract", "Subtract the second number from the first.", ab(), &["a", "b"], false),
            def("multiply", "Multiply two numbers and return the result.", ab(), &["a", "b"], false),
            def("divide", "Divide the first number by the second.", ab(), &["a", "b"], false),
            def("exponentiate", "Raise the first number to the power of the second.", ab(), &["a", "b"], false),
            def("square_root", "Return the square root of a number.", n("number"), &["n"], false),
            def("factorial", "Return the factorial of a whole number, up to 170.", n("integer"), &["n"], false),
            def("is_prime", "Check whether a whole number is prime.", n("integer"), &["n"], false),
        ],
        "clock" => vec![def(
            "get_current_time",
            "Get the current date and time. Call this whenever the answer depends on today's date or the time now.",
            json!({"timezone": {"type": "string", "description": "IANA time zone, such as Europe/Paris. Defaults to UTC."}}),
            &[],
            false,
        )],
        "web_reader" => vec![def(
            "read_url",
            "Fetch a public web page and return its text. Call this when the user gives an address or you need a page's content.",
            json!({"url": {"type": "string", "description": "An http or https address"}}),
            &["url"],
            false,
        )],
        "files" => vec![
            def("list_files", "List the files in the workspace.", json!({"path": {"type": "string", "description": "Folder to list. Defaults to the whole workspace."}}), &[], false),
            def("read_file", "Read a text file from the workspace.", json!({"path": path()}), &["path"], false),
            def("save_file", "Write text to a file in the workspace, replacing it if it exists.", json!({"path": path(), "contents": {"type": "string", "description": "The full contents of the file"}}), &["path", "contents"], true),
            def("delete_file", "Delete a file from the workspace.", json!({"path": path()}), &["path"], true),
        ],
        "shell" => vec![def(
            "run_shell_command",
            "Run a shell command in the workspace folder and return its output. Commands stop after 60 seconds.",
            json!({"command": {"type": "string", "description": "The command line to run"}}),
            &["command"],
            true,
        )],
        "goals" => vec![
            def("list_goals", "List the goals with their open tasks. Call this before proposing a task, to avoid duplicates.", json!({}), &[], false),
            def("propose_task", "Propose a task for a goal. It goes to the backlog, where a person decides whether to accept it.", json!({
                "goal_id": {"type": "string", "description": "The id of the goal"},
                "title": {"type": "string", "description": "What to do, as a short instruction"},
                "brief": {"type": "string", "description": "Why it matters and what a good result looks like"}}), &["goal_id", "title", "brief"], false),
        ],
        "memory" => vec![
            def("add_memory", "Save a lasting fact about the user, such as a preference or detail that will matter in later conversations.", json!({
                "memory": {"type": "string", "description": "The fact, as one sentence"},
                "topics": {"type": "array", "items": {"type": "string"}, "description": "One to three topic words"}}), &["memory"], false),
            def("delete_memory", "Delete a saved fact that is wrong or that the user asked to forget.", json!({"memory_id": {"type": "string", "description": "The id shown beside the memory"}}), &["memory_id"], false),
        ],
        "knowledge" => vec![def(
            "search_knowledge_base",
            "Search the documents added to Chronos. Call this before answering questions that those documents may cover.",
            json!({"query": {"type": "string", "description": "Key words to look for"}}),
            &["query"],
            false,
        )],
        _ => vec![],
    }
}

pub fn exists(name: &str) -> bool {
    TOOLKITS.iter().any(|(n, _)| *n == name)
}

pub async fn run(name: &str, args: &Value, cx: &ToolContext<'_>) -> Result<String, String> {
    let s = |k: &str| args[k].as_str().unwrap_or("");
    let f = |k: &str| args[k].as_f64().unwrap_or(0.0);
    match name {
        "add" => number("addition", f("a") + f("b")),
        "subtract" => number("subtraction", f("a") - f("b")),
        "multiply" => number("multiplication", f("a") * f("b")),
        "divide" if f("b") == 0.0 => Err("Division by zero is undefined".into()),
        "divide" => number("division", f("a") / f("b")),
        "exponentiate" => number("exponentiation", f("a").powf(f("b"))),
        "square_root" if f("n") < 0.0 => Err("The square root of a negative number is undefined".into()),
        "square_root" => number("square_root", f("n").sqrt()),
        "factorial" => {
            let n = f("n");
            if !(0.0..=170.0).contains(&n) {
                return Err("factorial takes a whole number from 0 to 170".into());
            }
            number("factorial", (1..=n as u32).fold(1.0, |a, b| a * b as f64))
        }
        "is_prime" => {
            let n = f("n");
            if n > 1e14 {
                return Err("is_prime takes numbers up to 100,000,000,000,000".into());
            }
            Ok(json!({"operation": "prime_check", "result": is_prime(n as i64)}).to_string())
        }
        "get_current_time" => {
            let zone = if s("timezone").is_empty() { "UTC" } else { s("timezone") };
            let tz: chrono_tz::Tz = zone.parse().map_err(|_| format!("Unknown time zone: {zone}"))?;
            Ok(chrono::Utc::now().with_timezone(&tz).format("%A, %Y-%m-%d %H:%M:%S %Z").to_string())
        }
        "read_url" => read_url(s("url")).await.map(|t| util::clip(&t, 20_000)),
        "list_files" => list_files(cx.workspace, s("path")),
        "read_file" => {
            let path = resolve(cx.workspace, s("path"))?;
            let size = std::fs::metadata(&path).map_err(|_| format!("File not found: {}", s("path")))?.len();
            if size > 1_000_000 {
                return Err("That file is larger than 1 MB".into());
            }
            std::fs::read_to_string(&path).map_err(|e| format!("Could not read {}: {e}", s("path")))
        }
        "save_file" => {
            let path = resolve(cx.workspace, s("path"))?;
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            std::fs::write(&path, s("contents")).map_err(|e| format!("Could not write {}: {e}", s("path")))?;
            Ok(format!("Saved {} ({} bytes)", s("path"), s("contents").len()))
        }
        "delete_file" => {
            let path = resolve(cx.workspace, s("path"))?;
            std::fs::remove_file(&path).map_err(|e| format!("Could not delete {}: {e}", s("path")))?;
            Ok(format!("Deleted {}", s("path")))
        }
        "run_shell_command" => shell(cx.workspace, s("command"), Duration::from_secs(60)).await,
        "list_goals" => goals::outline(cx.db).map_err(|e| e.text()),
        "propose_task" => {
            let body = json!({"goal_id": s("goal_id"), "title": s("title"), "brief": s("brief")});
            let task = goals::create_task(cx.db, &body, "agent").map_err(|e| e.text())?;
            Ok(format!("Proposed task {}", util::str_of(&task, "id")))
        }
        "add_memory" => {
            let memory = add_memory(cx.db, cx.user_id, s("memory"), args["topics"].clone()).map_err(|e| e.to_string())?;
            Ok(format!("Saved memory {}", util::str_of(&memory, "memory_id")))
        }
        "delete_memory" => {
            let id = s("memory_id");
            let owned = cx.db.get("memory", id).map_err(|e| e.to_string())?.is_some_and(|m| m["user_id"] == cx.user_id);
            if !owned {
                return Err(format!("Memory {id} not found"));
            }
            cx.db.delete("memory", id).map_err(|e| e.to_string())?;
            Ok("Deleted".into())
        }
        "search_knowledge_base" => {
            let hits = knowledge::search(cx.db, s("query"), 6).map_err(|e| e.to_string())?;
            if hits.is_empty() {
                return Ok("No matching documents.".into());
            }
            Ok(json!(hits.iter().map(|h| json!({"name": h["name"], "content": h["content"]})).collect::<Vec<_>>()).to_string())
        }
        other => Err(format!("Unknown tool: {other}")),
    }
}

pub fn add_memory(db: &Db, user: &str, text: &str, topics: Value) -> crate::db::Result<Value> {
    let id = util::new_id();
    let doc = json!({
        "memory_id": id, "memory": text, "topics": if topics.is_array() { topics } else { json!([]) },
        "agent_id": null, "team_id": null, "user_id": user, "updated_at": util::iso(util::now()),
    });
    db.put("memory", &id, &doc)?;
    Ok(doc)
}

fn number(operation: &str, result: f64) -> Result<String, String> {
    if !result.is_finite() {
        return Err("The result is too large or undefined".into());
    }
    Ok(json!({"operation": operation, "result": result}).to_string())
}

fn is_prime(n: i64) -> bool {
    n >= 2 && (2..).take_while(|d| d * d <= n).all(|d| n % d != 0)
}

/// Resolves a path inside the workspace. Rejects anything that leaves it, by `..`, by an absolute
/// path, or through a symbolic link.
fn resolve(root: &Path, path: &str) -> Result<PathBuf, String> {
    let outside = || format!("{path} is outside the workspace");
    let rel = Path::new(path);
    if path.is_empty() || !rel.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        return Err(outside());
    }
    let root = root.canonicalize().map_err(|e| format!("The workspace folder is missing: {e}"))?;
    let full = root.join(rel);
    let mut probe = full.as_path();
    while probe.symlink_metadata().is_err() {
        probe = probe.parent().ok_or_else(outside)?;
    }
    if !probe.canonicalize().map_err(|_| outside())?.starts_with(&root) {
        return Err(outside());
    }
    Ok(full)
}

fn list_files(root: &Path, path: &str) -> Result<String, String> {
    let start = if path.is_empty() || path == "." || path == "/" { root.to_owned() } else { resolve(root, path)? };
    let mut out = Vec::new();
    let mut stack = vec![start];
    'all: while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).map_err(|e| format!("Could not list {path}: {e}"))?.flatten() {
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                stack.push(entry.path());
            } else if kind.is_file() {
                let rel = entry.path().strip_prefix(root).map(|p| p.to_string_lossy().replace('\\', "/")).unwrap_or_default();
                out.push(rel);
            }
            if out.len() >= 500 {
                out.push("(there are more files than the 500 listed here)".into());
                break 'all;
            }
        }
    }
    out.sort();
    Ok(if out.is_empty() { "The workspace is empty.".into() } else { out.join("\n") })
}

/// Ends a command together with the programs that it started, when it is stopped before it finishes.
struct Family(Option<u32>);

impl Drop for Family {
    fn drop(&mut self) {
        let Some(id) = self.0 else { return };
        #[cfg(unix)]
        // SAFETY: a system call without pointers. The command leads a process group of its own.
        unsafe {
            libc::kill(-(id as libc::pid_t), libc::SIGKILL);
        }
        #[cfg(windows)]
        let _ = std::process::Command::new("taskkill").args(["/T", "/F", "/PID", &id.to_string()]).output();
        #[cfg(not(any(unix, windows)))]
        let _ = id;
    }
}

/// Reads to the end but keeps only the first part, so that endless output cannot fill the memory.
async fn first_part(source: Option<impl AsyncRead + Unpin>) -> String {
    let (mut kept, mut buffer) = (Vec::new(), vec![0; 16 * 1024]);
    if let Some(mut source) = source {
        while let Ok(n @ 1..) = source.read(&mut buffer).await {
            let room = 100_000usize.saturating_sub(kept.len());
            kept.extend_from_slice(&buffer[..n.min(room)]);
        }
    }
    String::from_utf8_lossy(&kept).into_owned()
}

async fn shell(dir: &Path, command: &str, limit: Duration) -> Result<String, String> {
    #[cfg(windows)]
    let mut start = {
        // `cmd` has quoting rules of its own, so the command line is passed on as it was written.
        let mut c = tokio::process::Command::new("cmd");
        c.raw_arg(format!("/D /S /C \"{command}\""));
        c
    };
    #[cfg(not(windows))]
    let mut start = {
        let mut c = tokio::process::Command::new("sh");
        c.arg("-c").arg(command);
        #[cfg(unix)]
        c.process_group(0);
        c
    };
    // What a command prints is saved with the run and sent to the model, so it does not get the keys.
    for name in models::key_names() {
        start.env_remove(name);
    }
    let mut child = start
        .current_dir(util::plain_path(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Could not start the command: {e}"))?;
    let mut family = Family(child.id());
    let work = async { tokio::join!(first_part(child.stdout.take()), first_part(child.stderr.take()), child.wait()) };
    let (mut text, err, status) = tokio::time::timeout(limit, work).await.map_err(|_| format!("The command was stopped after {} seconds", limit.as_secs()))?;
    family.0 = None;
    if !err.trim().is_empty() {
        text += &format!("\n[stderr]\n{err}");
    }
    let text = util::clip(text.trim(), 20_000);
    match status.map_err(|e| e.to_string())?.code() {
        Some(0) => Ok(if text.is_empty() { "(no output)".into() } else { text }),
        code => Err(format!("Exit code {}\n{text}", code.map_or("unknown".into(), |c| c.to_string()))),
    }
}

/// Only public addresses may be fetched: a page or a prompt must not be able to steer an agent into
/// reading services on this computer or its network.
fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, ..] = v4.octets();
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_broadcast()
                || v4.is_multicast()
                || v4.is_documentation()
                || a == 0
                || a >= 240
                || (a == 100 && (64..128).contains(&b))
                || (a == 198 && (18..20).contains(&b))
                || (a == 192 && b == 0))
        }
        IpAddr::V6(v6) => {
            let s = v6.segments();
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_public(v4.into());
            }
            // Global unicast only, without 6to4 and Teredo, which embed IPv4 addresses.
            (s[0] & 0xe000) == 0x2000 && s[0] != 0x2002 && !(s[0] == 0x2001 && s[1] < 0x200)
        }
    }
}

pub async fn read_url(url: &str) -> Result<String, String> {
    let mut url = reqwest::Url::parse(url).map_err(|_| "That is not a valid address".to_owned())?;
    for _ in 0..5 {
        if !matches!(url.scheme(), "http" | "https") {
            return Err("Only http and https addresses can be read".into());
        }
        let host = url.host_str().ok_or("The address has no host")?.trim_matches(['[', ']']).to_owned();
        let port = url.port_or_known_default().unwrap_or(443);
        let addrs: Vec<_> = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|_| format!("Could not find {host}"))?
            .collect();
        if addrs.is_empty() || !addrs.iter().all(|a| is_public(a.ip())) {
            return Err(format!("{host} is not a public address"));
        }
        // Connecting to the addresses just checked closes the gap in which DNS could change.
        let client = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .resolve_to_addrs(&host, &addrs)
            .timeout(Duration::from_secs(20))
            .user_agent("Chronos/0.1")
            .build()
            .map_err(|e| e.to_string())?;
        let mut r = client.get(url.clone()).send().await.map_err(|e| format!("Could not read {host}: {}", e.without_url()))?;
        if r.status().is_redirection() {
            let next = r.headers().get("location").and_then(|v| v.to_str().ok()).ok_or("The page redirects to nowhere")?;
            url = url.join(next).map_err(|_| "The page redirects to an invalid address".to_owned())?;
            continue;
        }
        if !r.status().is_success() {
            return Err(format!("{host} answered {}", r.status()));
        }
        let kind = r.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("text/html").to_lowercase();
        if !["text/", "json", "xml"].iter().any(|k| kind.contains(k)) {
            return Err(format!("{host} returned {kind}, which is not text"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = r.chunk().await.map_err(|e| e.without_url().to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > 3_000_000 {
                break;
            }
        }
        let text = String::from_utf8_lossy(&body).into_owned();
        return Ok(if kind.contains("html") { html_text(&text) } else { text });
    }
    Err("Too many redirects".into())
}

/// The readable text of an HTML page: tags, scripts and styles removed, common entities decoded.
pub fn html_text(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::new();
    let mut i = 0;
    while i < html.len() {
        let Some(open) = html[i..].find('<').map(|o| i + o) else {
            out.push_str(&html[i..]);
            break;
        };
        out.push_str(&html[i..open]);
        let rest = &lower[open..];
        let skip = ["script", "style", "noscript", "svg"].iter().find(|t| rest[1..].starts_with(**t));
        i = if rest.starts_with("<!--") {
            rest.find("-->").map_or(html.len(), |e| open + e + 3)
        } else if let Some(tag) = skip {
            rest.find(&format!("</{tag}")).and_then(|c| rest[c..].find('>').map(|e| open + c + e + 1)).unwrap_or(html.len())
        } else {
            let block = ["p", "br", "div", "li", "h1", "h2", "h3", "h4", "tr", "/p", "/div", "/li", "/h", "/tr", "/title"];
            if block.iter().any(|b| rest[1..].starts_with(b)) {
                out.push('\n');
            }
            rest.find('>').map_or(html.len(), |e| open + e + 1)
        };
    }
    let out = [("&nbsp;", " "), ("&lt;", "<"), ("&gt;", ">"), ("&quot;", "\""), ("&#39;", "'"), ("&amp;", "&")]
        .iter()
        .fold(out, |t, (a, b)| t.replace(a, b));
    let lines: Vec<String> = out.lines().map(|l| l.split_whitespace().collect::<Vec<_>>().join(" ")).filter(|l| !l.is_empty()).collect();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_in_the_workspace() {
        let root = std::env::temp_dir().join(util::new_id());
        std::fs::create_dir_all(root.join("sub")).unwrap();
        assert!(resolve(&root, "a/b.txt").is_ok());
        assert!(resolve(&root, "../x").is_err());
        assert!(resolve(&root, "sub/../../x").is_err());
        assert!(resolve(&root, "/etc/passwd").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
            assert!(resolve(&root, "link/passwd").is_err());
            std::os::unix::fs::symlink("/nonexistent/target", root.join("dangling")).unwrap();
            assert!(resolve(&root, "dangling").is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_command_ends_with_everything_it_started() {
        let dir = std::env::temp_dir();
        let long = Duration::from_secs(20);
        assert_eq!(shell(&dir, "echo hi", long).await.unwrap(), "hi");
        assert!(shell(&dir, "echo no >&2; exit 3", long).await.unwrap_err().starts_with("Exit code 3"));
        assert!(shell(&dir, "yes | head -c 5000000", long).await.unwrap().len() < 30_000);
        // The command waits for a second shell, which must not outlive it.
        let mark = dir.join(util::new_id()).display().to_string();
        let stopped = shell(&dir, &format!("sh -c 'touch {mark}.start; sleep 1; touch {mark}.end'; true"), Duration::from_millis(500)).await;
        assert!(stopped.unwrap_err().contains("stopped"));
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert!(std::fs::remove_file(format!("{mark}.start")).is_ok());
        assert!(std::fs::remove_file(format!("{mark}.end")).is_err());
    }

    #[test]
    fn private_addresses_are_refused() {
        for ip in ["127.0.0.1", "10.0.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "::1", "fe80::1", "fc00::1", "::ffff:127.0.0.1", "2002:7f00:1::"] {
            assert!(!is_public(ip.parse().unwrap()), "{ip}");
        }
        assert!(is_public("93.184.216.34".parse().unwrap()));
        assert!(is_public("2606:2800:220:1::1".parse().unwrap()));
    }

    #[test]
    fn html_becomes_text() {
        let t = html_text("<html><style>x{}</style><h1>Hi &amp; bye</h1><script>var a='<p>';</script><p>one<br>two</p></html>");
        assert_eq!(t, "Hi & bye\none\ntwo");
        assert_eq!(html_text("a < b é <"), "a");
    }

    #[test]
    fn primes() {
        assert!(is_prime(2) && is_prime(97) && !is_prime(1) && !is_prime(91) && !is_prime(-7));
    }
}
