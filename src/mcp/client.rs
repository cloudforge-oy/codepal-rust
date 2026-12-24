//! A small MCP client: tools over stdio or streamable HTTP. Sign-in (OAuth), resources and
//! prompts are not supported.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::config::Server;
use crate::agent::Cancel;
use crate::agent::gateway::{self, read_sse};
use crate::agent::tools::ToolOutput;
use crate::platform;

const PROTOCOL: &str = "2025-06-18";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const CALL_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_NAME: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    NeedsAuth,
    Other(String),
}

impl From<String> for Error {
    fn from(s: String) -> Error {
        Error::Other(s)
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Error::NeedsAuth => "needs sign-in",
            Error::Other(s) => s,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Tool {
    pub name: String,
    pub description: String,
    pub schema: Value,
    pub read_only: bool,
    /// The schema of its structured results.
    pub output: Option<Value>,
}

type Waiting = Arc<Mutex<HashMap<u64, mpsc::Sender<Value>>>>;

struct Stdio_ {
    child: Mutex<Child>,
    stdin: Arc<Mutex<Option<ChildStdin>>>,
    waiting: Waiting,
    stderr: Arc<Mutex<String>>,
}

struct Http {
    agent: ureq::Agent,
    url: String,
    headers: Vec<(String, String)>,
    session: Mutex<Option<String>>,
}

enum Transport {
    Stdio(Stdio_),
    Http(Arc<Http>),
}

pub struct Client {
    transport: Transport,
    next: AtomicU64,
    timeout: Duration,
    pub tools: Vec<Tool>,
    /// The server's own words on how to use it.
    pub instructions: String,
}

/// Replaces `${NAME}` with the environment variable; an unset one is an error.
fn expand(text: &str) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("${") {
        let after = &rest[at + 2..];
        let Some(end) = after.find('}') else { break };
        out.push_str(&rest[..at]);
        let name = &after[..end];
        if name == "CLOUDCODE_TOKEN" {
            return Err("CLOUDCODE_TOKEN is not given to MCP servers".into());
        }
        out.push_str(&std::env::var(name).map_err(|_| format!("environment variable {name} is not set"))?);
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

fn pairs(entry: &Value, key: &str) -> Result<Vec<(String, String)>, String> {
    let items = entry[key].as_object().into_iter().flatten();
    items.map(|(k, v)| Ok((k.clone(), expand(&v.as_str().map_or_else(|| v.to_string(), str::to_owned))?))).collect()
}

impl Client {
    /// Starts or reaches the server and lists its tools. Blocks; the returned client's processes
    /// end with [`Client::shutdown`].
    pub fn connect(server: &Server, cwd: &Path, cancel: &Cancel) -> Result<Client, Error> {
        let entry = &server.entry;
        let transport = if let Some(url) = entry["url"].as_str() {
            Transport::Http(Arc::new(Http {
                agent: gateway::agent(CONNECT_TIMEOUT),
                url: expand(url)?,
                headers: pairs(entry, "headers")?,
                session: Mutex::default(),
            }))
        } else {
            Transport::Stdio(spawn(entry, cwd)?)
        };
        let timeout = entry["timeout"].as_f64().filter(|t| *t > 0.0 && *t < 1e6).map_or(CALL_TIMEOUT, Duration::from_secs_f64);
        let mut client = Client { transport, next: AtomicU64::new(1), timeout, tools: Vec::new(), instructions: String::new() };
        match client.handshake(cancel) {
            Ok((tools, instructions)) => {
                (client.tools, client.instructions) = (tools, instructions);
                Ok(client)
            }
            Err(e) => {
                client.shutdown();
                Err(client.explain(e))
            }
        }
    }

    /// A server that dies at once usually says why on stderr.
    fn explain(&self, e: Error) -> Error {
        let Transport::Stdio(s) = &self.transport else { return e };
        let stderr = lock(&s.stderr);
        match (e, stderr.lines().rev().find(|l| !l.trim().is_empty())) {
            (Error::Other(m), Some(line)) => Error::Other(format!("{m}: {}", line.trim().chars().take(300).collect::<String>())),
            (e, _) => e,
        }
    }

    fn handshake(&self, cancel: &Cancel) -> Result<(Vec<Tool>, String), Error> {
        let info = json!({ "protocolVersion": PROTOCOL, "capabilities": {}, "clientInfo": { "name": "CodePal", "version": env!("CARGO_PKG_VERSION") } });
        let hello = self.request("initialize", info, CONNECT_TIMEOUT, cancel)?;
        self.initialized(cancel)?;
        let mut tools = Vec::new();
        let mut cursor = Value::Null;
        for _ in 0..100 {
            let params = if cursor.is_null() { json!({}) } else { json!({ "cursor": cursor }) };
            let page = self.request("tools/list", params, CONNECT_TIMEOUT, cancel)?;
            tools.extend(page["tools"].as_array().into_iter().flatten().filter_map(|t| {
                Some(Tool {
                    name: t["name"].as_str()?.to_owned(),
                    description: t["description"].as_str().unwrap_or("").to_owned(),
                    schema: Some(&t["inputSchema"])
                        .filter(|s| s.is_object())
                        .cloned()
                        .unwrap_or_else(|| json!({"type": "object", "properties": {}})),
                    read_only: t["annotations"]["readOnlyHint"].as_bool() == Some(true),
                    output: t.get("outputSchema").filter(|s| s.is_object()).cloned(),
                })
            }));
            cursor = page["nextCursor"].clone();
            if cursor.is_null() {
                break;
            }
        }
        Ok((tools, hello["instructions"].as_str().unwrap_or("").trim().to_owned()))
    }

    /// Over HTTP each message is a request of its own; servers want this one before any other.
    fn initialized(&self, cancel: &Cancel) -> Result<(), Error> {
        let Transport::Http(h) = &self.transport else { return self.notify("notifications/initialized", json!({})) };
        let (h, (tx, rx)) = (h.clone(), mpsc::channel());
        std::thread::spawn(move || {
            let _ = h.post(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized", "params": {} }), None);
            let _ = tx.send(());
        });
        let started = Instant::now();
        while rx.recv_timeout(Duration::from_millis(50)) == Err(RecvTimeoutError::Timeout) {
            if cancel.is_cancelled() || started.elapsed() > CONNECT_TIMEOUT {
                return Err("the server did not finish the handshake".to_owned().into());
            }
        }
        Ok(())
    }

    pub fn call(&self, tool: &str, args: &Value, cancel: &Cancel) -> ToolOutput {
        match self.request("tools/call", json!({ "name": tool, "arguments": args }), self.timeout, cancel) {
            Err(e) => ToolOutput::err(e.to_string()),
            Ok(result) => ToolOutput { value: Some(result.clone()), ..output(&result) },
        }
    }

    fn request(&self, method: &str, params: Value, timeout: Duration, cancel: &Cancel) -> Result<Value, Error> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let message = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        let (tx, rx) = mpsc::channel();
        match &self.transport {
            Transport::Stdio(s) => {
                lock(&s.waiting).insert(id, tx);
                send_line(&s.stdin, &message)?;
            }
            Transport::Http(h) => {
                let h = h.clone();
                std::thread::spawn(move || {
                    let reply = h.post(&message, Some(id)).unwrap_or_else(|e| match e {
                        Error::NeedsAuth => json!({ "needsAuth": true }),
                        Error::Other(m) => json!({ "error": { "message": m } }),
                    });
                    let _ = tx.send(reply);
                });
            }
        }
        let started = Instant::now();
        let reply = loop {
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(v) => break v,
                Err(RecvTimeoutError::Disconnected) => return Err("the server closed the connection".to_owned().into()),
                Err(RecvTimeoutError::Timeout) => {}
            }
            let why = if cancel.is_cancelled() {
                "Cancelled".to_owned()
            } else if started.elapsed() > timeout {
                format!("{method} timed out after {} seconds", timeout.as_secs())
            } else {
                continue;
            };
            if let Transport::Stdio(s) = &self.transport {
                lock(&s.waiting).remove(&id);
            }
            let _ = self.notify("notifications/cancelled", json!({ "requestId": id, "reason": why }));
            return Err(why.into());
        };
        if reply["needsAuth"] == true {
            return Err(Error::NeedsAuth);
        }
        if let Some(e) = reply.get("error") {
            return Err(e["message"].as_str().unwrap_or("unknown error").to_owned().into());
        }
        Ok(reply["result"].clone())
    }

    fn notify(&self, method: &str, params: Value) -> Result<(), Error> {
        let message = json!({ "jsonrpc": "2.0", "method": method, "params": params });
        match &self.transport {
            Transport::Stdio(s) => send_line(&s.stdin, &message).map_err(Error::from),
            Transport::Http(h) => {
                let h = h.clone();
                std::thread::spawn(move || h.post(&message, None));
                Ok(())
            }
        }
    }

    /// Closes the connection. A stdio server gets a moment to exit on its own before it, and
    /// anything it started, is killed.
    pub fn shutdown(&self) {
        match &self.transport {
            Transport::Http(h) => h.close(),
            Transport::Stdio(s) => {
                *lock(&s.stdin) = None;
                let mut child = lock(&s.child);
                let mut wait = |time: Duration| {
                    let until = Instant::now() + time;
                    while Instant::now() < until {
                        if !matches!(child.try_wait(), Ok(None)) {
                            return true;
                        }
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    false
                };
                if wait(Duration::from_millis(1500)) {
                    return;
                }
                let pid = child.id();
                platform::kill_tree(pid, false);
                std::thread::sleep(Duration::from_millis(500));
                if matches!(child.try_wait(), Ok(None)) {
                    platform::kill_tree(pid, true);
                    let _ = child.wait();
                }
            }
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn send_line(stdin: &Mutex<Option<ChildStdin>>, message: &Value) -> Result<(), String> {
    let mut guard = lock(stdin);
    let pipe = guard.as_mut().ok_or("the server is closed")?;
    pipe.write_all(format!("{message}\n").as_bytes()).and_then(|()| pipe.flush()).map_err(|_| "the server closed the connection".to_owned())
}

fn shell_script(command: &str) -> bool {
    Path::new(command.trim()).extension().is_some_and(|e| e.eq_ignore_ascii_case("sh") || e.eq_ignore_ascii_case("bash"))
}

fn spawn(entry: &Value, cwd: &Path) -> Result<Stdio_, String> {
    let command = entry["command"].as_str().filter(|c| !c.is_empty()).ok_or("no \"command\" or \"url\"")?;
    if cfg!(windows) && shell_script(command) {
        return Err(format!(
            "{command} is a Linux/macOS shell script, which Windows can't start. Use the program the script runs as the command, for example uvx or npx."
        ));
    }
    let args: Vec<String> =
        entry["args"].as_array().into_iter().flatten().filter_map(Value::as_str).map(expand).collect::<Result<_, _>>()?;
    let dir: PathBuf = entry["cwd"].as_str().map_or_else(|| cwd.to_owned(), |d| crate::agent::tools::resolve(cwd, d));
    let mut child = platform::own_tree(&mut Command::new(platform::program(command)))
        .args(args)
        .current_dir(dir)
        .env_remove("CLOUDCODE_TOKEN")
        .envs(pairs(entry, "env")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("could not start {command}: {e}"))?;
    let (stdin, stdout, stderr) = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let (Some(stdout), Some(mut stderr)) = (stdout, stderr) else { return Err("no pipes".into()) };
    let stdin = Arc::new(Mutex::new(stdin));
    let waiting = Waiting::default();

    let (w, i) = (waiting.clone(), stdin.clone());
    std::thread::spawn(move || {
        for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            let Ok(message) = serde_json::from_slice::<Value>(&line) else { continue };
            match (message.get("method").and_then(Value::as_str), message.get("id")) {
                (Some(method), Some(id)) => {
                    let _ = send_line(&i, &answer(method, id));
                }
                (None, Some(id)) => {
                    if let Some(tx) = id.as_u64().and_then(|id| lock(&w).remove(&id)) {
                        let _ = tx.send(message);
                    }
                }
                _ => {} // notifications
            }
        }
        lock(&w).clear(); // wakes every caller with a disconnect
    });
    let errors = Arc::new(Mutex::new(String::new()));
    let e = errors.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n @ 1..) = stderr.read(&mut buf) {
            let mut text = lock(&e);
            text.push_str(&String::from_utf8_lossy(&buf[..n]));
            if text.len() > 16_384 {
                let mut cut = text.len() - 8192;
                while !text.is_char_boundary(cut) {
                    cut += 1;
                }
                text.drain(..cut);
            }
        }
    });
    Ok(Stdio_ { child: Mutex::new(child), stdin, waiting, stderr: errors })
}

/// Requests a server may send us.
fn answer(method: &str, id: &Value) -> Value {
    if method == "ping" {
        json!({ "jsonrpc": "2.0", "id": id, "result": {} })
    } else {
        json!({ "jsonrpc": "2.0", "id": id, "error": { "code": -32601, "message": format!("Method not found: {method}") } })
    }
}

impl Http {
    fn with_headers<B>(&self, mut r: ureq::RequestBuilder<B>) -> ureq::RequestBuilder<B> {
        for (k, v) in &self.headers {
            r = r.header(k, v);
        }
        if let Some(id) = lock(&self.session).as_deref() {
            r = r.header("mcp-session-id", id).header("mcp-protocol-version", PROTOCOL);
        }
        r
    }

    fn post(&self, message: &Value, id: Option<u64>) -> Result<Value, Error> {
        let request = self.with_headers(self.agent.post(&self.url)).header("accept", "application/json, text/event-stream");
        let mut res = request.send_json(message).map_err(|e| Error::Other(e.to_string()))?;
        match res.status().as_u16() {
            401 => return Err(Error::NeedsAuth),
            200..300 => {}
            code => {
                let mut text = String::new();
                let _ = res.body_mut().as_reader().take(4096).read_to_string(&mut text);
                return Err(format!("HTTP {code} {}", text.trim().chars().take(200).collect::<String>()).into());
            }
        }
        let header = |name: &str| res.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned);
        if let Some(session) = header("mcp-session-id") {
            *lock(&self.session) = Some(session);
        }
        let Some(id) = id else { return Ok(Value::Null) };
        let sse = header("content-type").is_some_and(|t| t.starts_with("text/event-stream"));
        let reader = res.into_body().into_reader();
        let mut found = None;
        let mut check = |v: Value| {
            let batch = if let Value::Array(items) = v { items } else { vec![v] };
            found = batch.into_iter().find(|m| m["id"].as_u64() == Some(id) && m.get("method").is_none());
            found.is_none()
        };
        if sse {
            read_sse(reader, |data| serde_json::from_str(data).map_or(true, &mut check)).map_err(|e| e.to_string())?;
        } else {
            check(serde_json::from_reader(reader).map_err(|e| format!("not a JSON-RPC reply: {e}"))?);
        }
        found.ok_or_else(|| "the server did not answer the request".to_owned().into())
    }

    /// Ends the server-side session; best effort.
    fn close(&self) {
        if lock(&self.session).is_some() {
            let request = self.with_headers(self.agent.delete(&self.url));
            let _ = request.config().timeout_global(Some(Duration::from_secs(2))).build().call();
        }
    }
}

fn output(result: &Value) -> ToolOutput {
    let mut out = ToolOutput { is_error: result["isError"].as_bool() == Some(true), ..Default::default() };
    let mut texts = Vec::new();
    for block in result["content"].as_array().into_iter().flatten() {
        match block["type"].as_str() {
            Some("text") => texts.push(block["text"].as_str().unwrap_or("").to_owned()),
            Some("image") => {
                if let (Some(mime), Some(data)) = (block["mimeType"].as_str(), block["data"].as_str()) {
                    // A picture the gateway refuses would stay in the history and fail every later request.
                    let known = matches!(mime, "image/png" | "image/jpeg" | "image/gif" | "image/webp");
                    if known && data.len() <= crate::agent::tools::MAX_IMAGE_BYTES / 3 * 4 {
                        out.images.push((mime.into(), data.into()));
                    } else {
                        texts.push(format!("[{mime} image left out: too large or not a supported type]"));
                    }
                }
            }
            Some("resource") if block["resource"]["text"].is_string() => {
                texts.push(block["resource"]["text"].as_str().unwrap_or("").into())
            }
            Some("resource_link") => texts.push(format!("[resource: {}]", block["uri"].as_str().unwrap_or(""))),
            Some(other) => texts.push(format!("[{other} content is not supported]")),
            None => {}
        }
    }
    if texts.is_empty() && result["structuredContent"].is_object() {
        texts.push(result["structuredContent"].to_string());
    }
    // A server can return any amount; the model gets what a file read would give it.
    let text = texts.join("\n");
    let t = crate::agent::truncate::head(&text);
    out.text = match t.by {
        None => t.content,
        // Minified JSON is one long line: show its start.
        Some(_) if t.partial_line => {
            let end = (0..=crate::agent::truncate::MAX_BYTES.min(text.len())).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
            format!("{}\n\n[Output truncated: showing {end} of {} bytes]", &text[..end], text.len())
        }
        Some(_) => format!("{}\n\n[Output truncated: showing {} of {} lines]", t.content, t.lines, t.total_lines),
    };
    out
}

fn clean(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '_' }).collect()
}

/// `mcp__<server>`
pub fn namespace(server: &str) -> String {
    format!("mcp__{}", clean(server))
}

/// `mcp__<server>__<tool>` with everything but letters, digits and `_` replaced; long or taken
/// names get a hash suffix.
pub fn tool_name(server: &str, tool: &str, taken: impl Fn(&str) -> bool) -> String {
    let name = format!("mcp__{}__{}", clean(server), clean(tool));
    if name.len() <= MAX_NAME && !taken(&name) {
        return name;
    }
    let hash: String = Sha256::digest(format!("{server}\0{tool}")).iter().take(4).map(|b| format!("{b:02x}")).collect();
    format!("{}_{hash}", &name[..name.len().min(MAX_NAME - 9)])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_scripts() {
        assert!(shell_script("/home/me/blender-mcp.sh") && shell_script(r"C:\tools\Start.SH"));
        assert!(!shell_script("uvx") && !shell_script("bash") && !shell_script(r"C:\Program Files\Git\bin\bash.exe"));
        let started = spawn(&json!({ "command": "/nowhere/server.sh" }), Path::new("."));
        let error = started.err().unwrap();
        assert_eq!(error.contains("shell script"), cfg!(windows), "{error}");
        assert_eq!(error.contains("could not start"), !cfg!(windows), "{error}");
    }

    #[test]
    fn names() {
        assert_eq!(tool_name("a-b", "x.y", |_| false), "mcp__a_b__x_y");
        let long = tool_name("server", &"t".repeat(90), |_| false);
        assert_eq!(long.len(), MAX_NAME);
        assert_ne!(tool_name("a-b", "x", |_| true), "mcp__a_b__x");
    }

    #[test]
    fn images_the_gateway_would_refuse_are_left_out() {
        let image = |mime: &str, n: usize| serde_json::json!({"type": "image", "mimeType": mime, "data": "A".repeat(n)});
        let out = output(&serde_json::json!({"content": [image("image/png", 8), image("image/png", 7_000_000), image("image/tiff", 8)]}));
        assert_eq!(out.images.len(), 1);
        assert_eq!(out.text.matches("left out").count(), 2);
    }

    #[test]
    fn one_long_line_is_cut_not_dropped() {
        let out = output(&serde_json::json!({"content": [{"type": "text", "text": "é".repeat(100_000)}]}));
        assert!(out.text.starts_with("éé") && out.text.contains("of 200000 bytes"));
    }

    #[test]
    fn expansion() {
        let home = std::env::var("HOME").unwrap();
        assert_eq!(expand("a ${HOME}/b $c ${").unwrap(), format!("a {home}/b $c ${{"));
        assert!(expand("x ${CLOUDCODE_TOKEN}").unwrap_err().contains("not given"));
        assert!(expand("${CODEPAL_SURELY_UNSET}").unwrap_err().contains("CODEPAL_SURELY_UNSET"));
    }
}
